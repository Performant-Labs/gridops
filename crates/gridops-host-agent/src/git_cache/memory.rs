//! The memory a check of a mirror's history may put its copy in (#406).
//!
//! A check writes a whole second copy of its mirror ([`super::store`]). With
//! an amount set (`GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`; 0, the default,
//! is off) the copy goes to a memory file system instead of the disk, in a
//! directory made fresh for it that only the agent's user can enter.
//! [`CheckMemory`] refuses a copy, and the check runs on disk as it does
//! without the amount, when:
//!
//! - the directory the copies go under is not on a tmpfs, or the tmpfs is
//!   too full;
//! - the copy, with those of the checks running now, needs more than the
//!   amount. A check never waits for room;
//! - the machine has less available memory than all of those need and
//!   [`MARGIN`]. A memory limit on the agent's own cgroup counts too, since
//!   the copy is charged to it.
//!
//! What a copy needs is an estimate from the mirror's size, and is held for
//! the check until its copy is gone. The copy never outgrows it: the pack
//! goes to `git index-pack` through [`pass`], which stops before a byte too
//! many, the index counted in advance.
//!
//! A [`MemoryCopy`] is removed when it is dropped, however its check ends.
//! One a killed agent left is removed when an agent with the same root starts
//! ([`CheckMemory::remove_leftovers`]).

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use super::{MIB, maintenance::size, store::lock};

/// Where the copies go: the memory file system every Linux host has for its
/// programs. Containers get one of their own, never the host's.
pub(super) const DIR: &str = "/dev/shm";
/// The memory that must stay available beside the checks' copies, for what
/// jobs start while a copy is made.
const MARGIN: u64 = 1 << 30;
/// What the name of every copy's directory starts with; the id of the
/// cache's root follows.
const PREFIX: &str = "gridops-git-cache-check-";
/// The pages held for what a copy takes besides its pack and the entries of
/// its indexes: the last, partly used page of each file (`HEAD`, `config`
/// and its lock, the pack, its `.idx` and its `.rev`) and the indexes'
/// headers and trailers, just over 1 KiB.
const SPARE_PAGES: u64 = 8;
/// What `git index-pack` writes for each object: its id, checksum and offset
/// in the `.idx`, its position in the `.rev`.
const INDEX_ENTRY: u64 = 20 + 4 + 4 + 4;
/// What the `.idx` may hold besides for an object of a pack over 2 GiB.
const LARGE_OFFSET: u64 = 8;
/// What a copy is expected to need besides an eighth more than its mirror's
/// objects take: the index entries of 2,000 loose objects, which have none in
/// the mirror. A small fetch leaves its objects loose until the hourly
/// upkeep packs them.
const LOOSE_ENTRIES: u64 = 2_000 * INDEX_ENTRY;
/// A pack's header: `PACK`, its version, and how many objects it holds.
const PACK_HEADER: usize = 12;
/// How often removing a copy is tried: a `git` killed with its check may
/// still be ending.
const REMOVALS: u32 = 5;

/// Reads the available memory in bytes; `None` when it cannot be read.
pub(super) type Available = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// The memory all checks share.
pub(super) struct CheckMemory {
    /// The most all copies together may hold, in bytes.
    amount: u64,
    /// The directory the copies go under.
    dir: PathBuf,
    /// What the names of this cache's copies start with.
    prefix: String,
    available: Available,
    /// What every copy is taken to need, in place of [`needed`]. For tests.
    estimate: Option<u64>,
    /// What the copies there are now may hold, in bytes.
    reserved: Mutex<u64>,
}

impl CheckMemory {
    /// `amount` bytes for the copies of the cache whose files are in `root`,
    /// under `dir`.
    pub(super) fn new(
        root: &Path,
        amount: u64,
        dir: PathBuf,
        available: Available,
        estimate: Option<u64>,
    ) -> Self {
        use sha2::{Digest as _, Sha256};
        // Another cache on the machine, run by the same user, has another
        // root: its copies are not this one's to remove.
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let id = crate::tree::hex(&Sha256::digest(root.as_os_str().as_encoded_bytes()));
        Self {
            amount,
            dir,
            prefix: format!("{PREFIX}{}-", &id[..16]),
            available,
            estimate,
            reserved: Mutex::new(0),
        }
    }

    /// Logs where the checks' copies go, when an amount is set.
    pub(super) fn announce(&self) {
        let amount = mb(self.amount);
        match tmpfs(&self.dir) {
            Ok(_) => tracing::info!(
                "Git cache: checks of the mirrors' history use up to {amount} of memory, in {}",
                self.dir.display()
            ),
            Err(error) => tracing::warn!(
                "Git cache: checks of the mirrors' history run on disk, not in the {amount} of memory set: {error:#}"
            ),
        }
    }

    /// Removes the copies an agent with this cache's root left when it was
    /// killed. Only before the first check: a running check's copy looks the
    /// same.
    pub(super) fn remove_leftovers(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with(&self.prefix)
            {
                continue;
            }
            let leftover = entry.path();
            match std::fs::remove_dir_all(&leftover) {
                Ok(()) => tracing::info!(
                    "Git cache: removed {} from memory, which a killed agent left",
                    leftover.display()
                ),
                Err(error) => {
                    tracing::warn!("Git cache: cannot remove {}: {error}", leftover.display());
                }
            }
        }
    }

    /// A new, empty directory in memory for a copy of `mirror`, with room
    /// held for it, or why there is none.
    pub(super) async fn copy(self: &Arc<Self>, mirror: &Path) -> Result<MemoryCopy> {
        let space = tmpfs(&self.dir)?;
        let spare = SPARE_PAGES.saturating_mul(space.page);
        let needs = match self.estimate {
            Some(estimate) => estimate,
            None => needed(mirror).await?.saturating_add(spare),
        };
        if let Some(free) = space.free {
            ensure!(
                free >= needs,
                "its copy needs {} and {} has {} free",
                mb(needs),
                self.dir.display(),
                mb(free)
            );
        }
        self.reserve(needs)?;
        // From here on dropping it gives the room back.
        let copy = MemoryCopy {
            path: self
                .dir
                .join(format!("{}{}", self.prefix, uuid::Uuid::new_v4())),
            room: needs.saturating_sub(spare),
            reserved: needs,
            memory: Arc::clone(self),
        };
        create_private(&copy.path)
            .with_context(|| format!("cannot create {}", copy.path.display()))?;
        Ok(copy)
    }

    /// Holds `needs` bytes of the amount, if they are left of it and the
    /// machine has them.
    fn reserve(&self, needs: u64) -> Result<()> {
        let mut reserved = lock(&self.reserved);
        let together = reserved.saturating_add(needs);
        ensure!(
            together <= self.amount,
            "its copy needs {}, and other checks use {} of the {} set",
            mb(needs),
            mb(*reserved),
            mb(self.amount)
        );
        let available = (self.available)().context("the available memory cannot be read")?;
        // What other copies hold already is no longer available, so this
        // counts it twice: it errs towards the disk.
        ensure!(
            available >= together.saturating_add(MARGIN),
            "{} of memory are available, and the checks' copies need {} with {} left over",
            mb(available),
            mb(together),
            mb(MARGIN)
        );
        *reserved = together;
        Ok(())
    }
}

/// `bytes` in MB, rounded up, for the log.
fn mb(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(MIB))
}

/// A check's directory in memory, and the room held for it: both are given
/// back when this is dropped, which blocks while the files are removed.
pub(super) struct MemoryCopy {
    path: PathBuf,
    /// The most its pack and the entries of its indexes may take.
    room: u64,
    reserved: u64,
    memory: Arc<CheckMemory>,
}

impl MemoryCopy {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// What [`pass`] may take for the copy's pack.
    pub(super) fn room(&self) -> u64 {
        self.room
    }
}

impl Drop for MemoryCopy {
    fn drop(&mut self) {
        let mut tried = 1;
        let removed = loop {
            match std::fs::remove_dir_all(&self.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break Ok(()),
                Err(_) if tried < REMOVALS => {
                    tried += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                removed => break removed,
            }
        };
        match removed {
            Ok(()) => {
                let mut reserved = lock(&self.memory.reserved);
                *reserved = reserved.saturating_sub(self.reserved);
            }
            // It still takes memory, so its room stays held.
            Err(error) => tracing::warn!(
                "Git cache: cannot remove {} from memory, so {} of the memory for checks stay in use until the agent restarts: {error}",
                self.path.display(),
                mb(self.reserved)
            ),
        }
    }
}

/// Creates the directory `path`, which must not exist yet, for the agent's
/// user alone.
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// What a copy of `mirror` is expected to need: the size of its objects,
/// indexes included, an eighth more, and [`LOOSE_ENTRIES`]. The pack `git
/// pack-objects` makes of them reuses their deltas, so it is seldom larger
/// than they are.
async fn needed(mirror: &Path) -> Result<u64> {
    let objects = mirror.join("objects");
    let size = tokio::task::spawn_blocking(move || size(&objects))
        .await
        .context("cannot measure the mirror")?;
    Ok(size.saturating_add(size / 8).saturating_add(LOOSE_ENTRIES))
}

/// Passes `pack`, from `git pack-objects`, on to `git index-pack` while it
/// and the index entries of its objects fit in `room` bytes. Answers whether
/// the whole pack did; no byte past the room is passed on.
pub(super) async fn pass(
    mut pack: impl AsyncRead + Unpin,
    index_pack: &mut (impl AsyncWrite + Unpin),
    room: u64,
) -> std::io::Result<bool> {
    let mut header = Vec::with_capacity(PACK_HEADER);
    (&mut pack)
        .take(PACK_HEADER as u64)
        .read_to_end(&mut header)
        .await?;
    // A shorter one is no pack, which `git index-pack` says.
    let objects = header
        .last_chunk::<4>()
        .filter(|_| header.len() == PACK_HEADER)
        .map_or(0, |count| u32::from_be_bytes(*count));
    let entry = if room > 1 << 31 {
        INDEX_ENTRY + LARGE_OFFSET
    } else {
        INDEX_ENTRY
    };
    let taken = u64::from(objects) * entry + header.len() as u64;
    let Some(left) = room.checked_sub(taken) else {
        return Ok(false);
    };
    index_pack.write_all(&header).await?;
    tokio::io::copy(&mut (&mut pack).take(left), index_pack).await?;
    Ok(pack.read(&mut [0]).await? == 0)
}

/// A tmpfs: its page size, and the bytes free in it unless it has no limit.
struct Space {
    page: u64,
    free: Option<u64>,
}

/// The tmpfs `path` is on, as the kernel says; an error when it is on
/// anything else.
#[cfg(target_os = "linux")]
fn tmpfs(path: &Path) -> Result<Space> {
    /// `TMPFS_MAGIC` in the kernel's `linux/magic.h`.
    const TMPFS: u64 = 0x0102_1994;
    let found = rustix::fs::statfs(path)
        .with_context(|| format!("cannot tell what file system {} is on", path.display()))?;
    ensure!(
        u64::try_from(found.f_type).is_ok_and(|kind| kind == TMPFS),
        "{} is not on a memory file system (tmpfs)",
        path.display()
    );
    let page = u64::try_from(found.f_bsize).context("the tmpfs has no page size")?;
    Ok(Space {
        page,
        free: (found.f_blocks > 0).then(|| found.f_bavail.saturating_mul(page)),
    })
}

#[cfg(not(target_os = "linux"))]
fn tmpfs(_path: &Path) -> Result<Space> {
    anyhow::bail!("this needs a tmpfs, which only Linux has")
}

/// The memory a check could still take, in bytes: what the machine has
/// available (`MemAvailable`), or less when a memory limit on the agent's
/// cgroup leaves less. `None` when either cannot be read.
#[cfg(target_os = "linux")]
pub(super) fn available() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let machine = crate::probe::meminfo_kib(&meminfo, "MemAvailable:")?.checked_mul(1024)?;
    let own = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    Some(machine.min(cgroup_room(&own, Path::new("/sys/fs/cgroup"))?))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn available() -> Option<u64> {
    None
}

/// What the memory limits (`memory.max`, `memory.high`) of the cgroup that
/// `own` (`/proc/self/cgroup`) names, and of those above it, leave, under
/// the cgroup v2 file system at `root`; `u64::MAX` when none is set. A copy
/// is charged to the agent's cgroup, so one over a limit could get the agent
/// killed. `None` when a limit's use cannot be read, or when cgroup v1
/// limits memory, which is not read here.
#[cfg(target_os = "linux")]
fn cgroup_room(own: &str, root: &Path) -> Option<u64> {
    let mut room = u64::MAX;
    for line in own.lines() {
        // `<hierarchy>:<controllers>:<path>`; v2's has no controllers.
        let mut fields = line.splitn(3, ':').skip(1);
        let (controllers, path) = (fields.next()?, fields.next()?);
        if controllers.split(',').any(|name| name == "memory") {
            return None;
        }
        if !controllers.is_empty() {
            continue;
        }
        let own = root.join(path.trim_start_matches('/'));
        for group in own.ancestors().take_while(|group| group.starts_with(root)) {
            for limit in ["memory.max", "memory.high"] {
                // The root has none, nor has a group without the controller.
                let Ok(limit) = std::fs::read_to_string(group.join(limit)) else {
                    continue;
                };
                if limit.trim() != "max" {
                    let limit: u64 = limit.trim().parse().ok()?;
                    room = room.min(limit.saturating_sub(cgroup_use(group)?));
                }
            }
        }
    }
    Some(room)
}

/// The memory the cgroup at `group` uses, less the file cache the kernel
/// takes back first: a limit fills up with that and kills nothing for it.
#[cfg(target_os = "linux")]
fn cgroup_use(group: &Path) -> Option<u64> {
    let current = std::fs::read_to_string(group.join("memory.current")).ok()?;
    let current: u64 = current.trim().parse().ok()?;
    let stat = std::fs::read_to_string(group.join("memory.stat")).unwrap_or_default();
    let cache = stat
        .lines()
        .find_map(|line| line.strip_prefix("inactive_file "))
        .and_then(|bytes| bytes.trim().parse().ok())
        .unwrap_or(0);
    Some(current.saturating_sub(cache))
}
