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
//! One a killed agent left is removed when a cache with the same root starts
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{io::Write as _, os::unix::fs::PermissionsExt as _};

    use anyhow::ensure;

    use super::*;
    use crate::git_cache::Config;

    /// The cache over `root` with 8 MiB for copies under `dir`, on a machine
    /// with any amount of memory available, each copy taken to need `needs`.
    fn memory(root: &Path, dir: PathBuf, needs: u64) -> Arc<CheckMemory> {
        let plenty: Available = Arc::new(|| Some(u64::MAX));
        Arc::new(CheckMemory::new(root, 8 * MIB, dir, plenty, Some(needs)))
    }

    /// The directory an agent configured with nothing else puts copies in,
    /// when it is a tmpfs; `None`, said past the harness's capture, when
    /// this machine has none and none is required.
    fn default_dir(root: &Path) -> Result<Option<PathBuf>> {
        let dir = Config::new(root.to_path_buf(), "127.0.0.1:0".parse()?).check_memory_dir;
        ensure!(
            dir == Path::new("/dev/shm"),
            "the copies go in {}",
            dir.display()
        );
        if tmpfs(&dir).is_ok() {
            return Ok(Some(dir));
        }
        ensure!(
            std::env::var_os("GRIDOPS_TEST_REQUIRE_TMPFS").is_none(),
            "GRIDOPS_TEST_REQUIRE_TMPFS is set, and /dev/shm is not a tmpfs"
        );
        writeln!(
            std::io::stderr(),
            "SKIPPED: /dev/shm is not a tmpfs on this machine"
        )?;
        Ok(None)
    }

    #[tokio::test]
    async fn by_default_each_copy_gets_a_new_private_directory_in_dev_shm() -> Result<()> {
        let root = tempfile::tempdir()?;
        let Some(dir) = default_dir(root.path())? else {
            return Ok(());
        };
        let memory = memory(root.path(), dir.clone(), MIB);
        let first = memory.copy(root.path()).await?;
        let second = memory.copy(root.path()).await?;
        let paths = [first.path().to_path_buf(), second.path().to_path_buf()];
        ensure!(paths[0] != paths[1], "two copies share {:?}", paths[0]);
        for path in &paths {
            ensure!(path.parent() == Some(&dir), "a copy is at {path:?}");
            let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
            ensure!(mode == 0o700, "a copy's directory has mode {mode:o}");
        }
        drop((first, second));
        ensure!(!paths.iter().any(|path| path.exists()), "a copy was left");
        Ok(())
    }

    #[tokio::test]
    async fn a_copy_larger_than_what_the_tmpfs_has_free_is_refused() -> Result<()> {
        let root = tempfile::tempdir()?;
        let Some(dir) = default_dir(root.path())? else {
            return Ok(());
        };
        let plenty: Available = Arc::new(|| Some(u64::MAX));
        let huge = Some(u64::MAX / 2);
        let memory = Arc::new(CheckMemory::new(root.path(), u64::MAX, dir, plenty, huge));
        let refused = match memory.copy(root.path()).await {
            Ok(_) => String::new(),
            Err(why) => why.to_string(),
        };
        ensure!(
            refused.ends_with("free"),
            "not refused as too big: {refused:?}"
        );
        Ok(())
    }

    /// Every test injects the reading, so only this one would notice a real
    /// one that never answers, which would leave every check on disk.
    #[test]
    fn the_machines_available_memory_can_be_read() -> Result<()> {
        let own = std::fs::read_to_string("/proc/self/cgroup")?;
        // `<hierarchy>:<controllers>:<path>`; only cgroup v1 names `memory`.
        let v1 = own.lines().any(|line| {
            line.split(':')
                .nth(1)
                .is_some_and(|names| names.split(',').any(|name| name == "memory"))
        });
        if v1 {
            // cgroup v1 limits memory here: unread, by design.
            writeln!(
                std::io::stderr(),
                "SKIPPED the_machines_available_memory_can_be_read: cgroup v1 limits memory on this machine, and the agent does not read it"
            )?;
            return Ok(());
        }
        let meminfo = std::fs::read_to_string("/proc/meminfo")?;
        let total = crate::probe::meminfo_kib(&meminfo, "MemTotal:").map(|kib| kib * 1024);
        let read = available();
        ensure!(
            read.is_some() && read <= total,
            "read {read:?} available of {total:?}"
        );
        Ok(())
    }

    /// A cgroup v2 tree under `root`: each group's path and its files.
    fn cgroups(root: &Path, groups: &[(&str, &[(&str, &str)])]) -> Result<()> {
        for (group, files) in groups {
            std::fs::create_dir_all(root.join(group))?;
            for (name, text) in *files {
                std::fs::write(root.join(group).join(name), text)?;
            }
        }
        Ok(())
    }

    #[test]
    fn the_tightest_memory_limit_on_or_above_the_agent_is_what_is_left() -> Result<()> {
        let root = tempfile::tempdir()?;
        let own = "0::/system.slice/agent.service\n";
        cgroups(root.path(), &[("system.slice/agent.service", &[])])?;
        ensure!(cgroup_room(own, root.path()) == Some(u64::MAX), "no limit");

        // The slice's limit leaves 5000 - (4000 - 1000 of file cache).
        cgroups(
            root.path(),
            &[(
                "system.slice",
                &[
                    ("memory.max", "5000\n"),
                    ("memory.current", "4000\n"),
                    ("memory.stat", "anon 3000\ninactive_file 1000\n"),
                ],
            )],
        )?;
        let room = cgroup_room(own, root.path());
        ensure!(room == Some(2000), "under the slice's limit: {room:?}");

        // The agent's own `memory.high` is tighter.
        cgroups(
            root.path(),
            &[(
                "system.slice/agent.service",
                &[
                    ("memory.max", "max\n"),
                    ("memory.high", "1500\n"),
                    ("memory.current", "900\n"),
                ],
            )],
        )?;
        let room = cgroup_room(own, root.path());
        ensure!(room == Some(600), "under the unit's limit: {room:?}");
        Ok(())
    }

    #[test]
    fn a_memory_limit_that_cannot_be_read_leaves_no_answer() -> Result<()> {
        let root = tempfile::tempdir()?;
        // A limit whose use is unknown.
        cgroups(root.path(), &[("agent", &[("memory.max", "5000\n")])])?;
        ensure!(cgroup_room("0::/agent\n", root.path()).is_none(), "no use");
        // cgroup v1 limits memory.
        let v1 = "4:memory:/agent\n0::/\n";
        ensure!(cgroup_room(v1, root.path()).is_none(), "cgroup v1");
        Ok(())
    }

    #[test]
    fn the_start_up_sweep_keeps_the_copies_of_a_cache_with_another_root() -> Result<()> {
        let (ours, theirs) = (tempfile::tempdir()?, tempfile::tempdir()?);
        // The sweep reads names only, so any directory serves.
        let dir = tempfile::tempdir()?;
        let sweeping = memory(ours.path(), dir.path().to_path_buf(), MIB);
        let other = memory(theirs.path(), dir.path().to_path_buf(), MIB);
        let left = dir.path().join(format!("{}left", sweeping.prefix));
        let live = dir.path().join(format!("{}live", other.prefix));
        std::fs::create_dir(&left)?;
        std::fs::create_dir(&live)?;
        sweeping.remove_leftovers();
        ensure!(!left.exists(), "its own leftover stayed");
        ensure!(live.exists(), "another cache's copy was removed");
        Ok(())
    }

    /// A pack's header for `objects` objects, then `body` bytes.
    fn pack(objects: u32, body: usize) -> Vec<u8> {
        let mut pack = b"PACK\0\0\0\x02".to_vec();
        pack.extend(objects.to_be_bytes());
        pack.resize(PACK_HEADER + body, 7);
        pack
    }

    #[tokio::test]
    async fn a_pack_is_passed_on_only_while_it_and_its_index_entries_fit() -> Result<()> {
        let sent = pack(10, 1000);
        let entries = 10 * INDEX_ENTRY;
        let fits = sent.len() as u64 + entries;

        let mut got = Vec::new();
        ensure!(pass(&sent[..], &mut got, fits).await?, "it fits exactly");
        ensure!(got == sent, "it was not passed on whole");

        let mut got = Vec::new();
        ensure!(!pass(&sent[..], &mut got, fits - 1).await?, "a byte over");
        ensure!(
            got.len() as u64 + entries < fits,
            "{} bytes and the entries do not fit",
            got.len()
        );

        // Over 2 GiB an entry may be longer, so as many objects as would fit
        // at the shorter length do not, and nothing is written.
        let mut got = Vec::new();
        let room = (1 << 31) + 1;
        ensure!(!pass(&pack(60_000_000, 0)[..], &mut got, room).await?);
        ensure!(got.is_empty(), "{} bytes were written", got.len());
        Ok(())
    }
}
