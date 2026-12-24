//! Host facts the agent can read without privileges. Backends are added by
//! the platform adapters; until then the agent reports only its physical root
//! domain, and unknown values stay unknown rather than zero.

use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};
#[cfg(target_os = "linux")]
use std::{io::ErrorKind, path::PathBuf};

use gridops_core::fleet::{
    domain::{Architecture, ExecutionOs},
    ids::UpstreamText,
    protocol::{
        inventory::{
            DomainKind, ObservedCapacity, ObservedDiskIo, ObservedDomain, ObservedIoPressure,
            ObservedSample, SampleCoverage,
        },
        primitives::{BasisPoints, BrowserUint53, WireTimestamp},
    },
};

pub const ROOT_DOMAIN: &str = "root";

pub const fn host_os() -> ExecutionOs {
    if cfg!(target_os = "macos") {
        ExecutionOs::Macos
    } else if cfg!(target_os = "windows") {
        ExecutionOs::Windows
    } else {
        ExecutionOs::Linux
    }
}

pub const fn architecture() -> Architecture {
    if cfg!(target_arch = "aarch64") {
        Architecture::Arm64
    } else {
        Architecture::X64
    }
}

/// The host's architecture as the wire spells it, which is also how Node's `os.arch()`, and so
/// `@actions/tool-cache`, names it in a runner's tool cache: `x64` or `arm64`.
pub const fn architecture_name() -> &'static str {
    match architecture() {
        Architecture::Arm64 => "arm64",
        Architecture::X64 => "x64",
    }
}

/// The kernel's boot identity, so the server can tell a reboot from a
/// reconnect. When the OS doesn't expose one, a per-process value is used,
/// which makes every restart look like a reboot: the conservative choice.
pub fn boot_id() -> String {
    static PROCESS_BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    #[cfg(target_os = "linux")]
    if let Ok(id) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        return id.trim().to_owned();
    }
    #[cfg(target_os = "macos")]
    if let Ok(output) = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .output()
    {
        let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() && !id.is_empty() {
            return id;
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(boot) = powershell(
        "(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString('o')",
    ) {
        if !boot.is_empty() {
            return format!("windows-{boot}");
        }
    }
    PROCESS_BOOT
        .get_or_init(|| format!("process-{}", uuid::Uuid::new_v4()))
        .clone()
}

/// One reading of the host's capacity and use. Missing values stay unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Measurement {
    /// The CPUs this process may use, in thousandths of a CPU: the physical
    /// domain's CPU capacity.
    pub cpu_total_millis: Option<u64>,
    pub memory_total_mib: Option<u64>,
    pub memory_used_mib: Option<u64>,
    /// One-minute load average as CPU demand, in thousandths of a CPU.
    pub cpu_used_millis: Option<u64>,
    pub uptime_seconds: Option<u64>,
    /// Total and free bytes of the root filesystem: the disk runners and
    /// their logs share with the host.
    pub disk_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    /// The host's I/O pressure (`/proc/pressure/io`, #363): Linux with PSI
    /// only.
    pub io_pressure: Option<ObservedIoPressure>,
}

/// Reads the root filesystem's total and free bytes: the disk runners and
/// their logs share with the host.
#[cfg(unix)]
fn disk_bytes() -> Option<(u64, u64)> {
    gridops_core::disk::filesystem_bytes(std::path::Path::new("/"))
}

/// The CPUs this process may use, in thousandths of a CPU.
fn cpu_total_millis() -> Option<u64> {
    std::thread::available_parallelism()
        .ok()
        .and_then(|count| u64::try_from(count.get()).ok())
        .and_then(|count| count.checked_mul(1000))
}

/// The value of `/proc/meminfo`'s line `name` (such as `MemAvailable:`), in
/// KiB, given the file's text.
#[cfg(target_os = "linux")]
pub(crate) fn meminfo_kib(meminfo: &str, name: &str) -> Option<u64> {
    meminfo
        .lines()
        .find(|line| line.starts_with(name))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
}

/// Reads memory and load without privileges.
pub fn measure() -> Measurement {
    #[cfg(target_os = "linux")]
    {
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let field = |name: &str| meminfo_kib(&meminfo, name).map(|kib| kib / 1024);
        let total = field("MemTotal:");
        let available = field("MemAvailable:");
        let load = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|value| value.split_whitespace().next().map(str::to_owned));
        let uptime = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|value| value.split_whitespace().next().map(str::to_owned));
        let (disk_total_bytes, disk_free_bytes) = disk_bytes().unzip();
        return Measurement {
            cpu_total_millis: cpu_total_millis(),
            memory_total_mib: total,
            memory_used_mib: total
                .zip(available)
                .map(|(total, free)| total.saturating_sub(free)),
            cpu_used_millis: load.as_deref().and_then(millis),
            uptime_seconds: uptime
                .as_deref()
                .and_then(|value| value.split('.').next()?.parse().ok()),
            disk_total_bytes,
            disk_free_bytes,
            io_pressure: std::fs::read_to_string("/proc/pressure/io")
                .ok()
                .and_then(|text| parse_io_pressure(&text)),
        };
    }
    #[cfg(target_os = "macos")]
    {
        let sysctl = |name: &str| {
            std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", name])
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        };
        let total = sysctl("hw.memsize")
            .and_then(|value| value.parse::<u64>().ok())
            .map(|bytes| bytes / (1024 * 1024));
        let used = std::process::Command::new("/usr/bin/vm_stat")
            .output()
            .ok()
            .and_then(|output| vm_stat_used_mib(&String::from_utf8_lossy(&output.stdout)));
        let load = sysctl("vm.loadavg").and_then(|value| {
            value
                .trim_matches(['{', '}', ' '])
                .split_whitespace()
                .next()
                .and_then(millis)
        });
        let (disk_total_bytes, disk_free_bytes) = disk_bytes().unzip();
        return Measurement {
            cpu_total_millis: cpu_total_millis(),
            memory_total_mib: total,
            memory_used_mib: used,
            cpu_used_millis: load,
            uptime_seconds: None,
            disk_total_bytes,
            disk_free_bytes,
            io_pressure: None,
        };
    }
    #[cfg(target_os = "windows")]
    {
        // Total/free physical memory in KiB and average CPU load percent.
        let reading = powershell(
            "$o=Get-CimInstance Win32_OperatingSystem; $c=(Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average; $d=Get-CimInstance Win32_LogicalDisk -Filter \"DeviceID='$env:SystemDrive'\"; '{0} {1} {2} {3} {4}' -f $o.TotalVisibleMemorySize,$o.FreePhysicalMemory,$c,$d.Size,$d.FreeSpace",
        )
        .unwrap_or_default();
        let mut fields = reading
            .split_whitespace()
            .map(|value| value.parse::<f64>().ok());
        let (total, free, load, disk_total, disk_free) = (
            fields.next().flatten(),
            fields.next().flatten(),
            fields.next().flatten(),
            fields.next().flatten(),
            fields.next().flatten(),
        );
        let cores = std::thread::available_parallelism().map_or(1, |count| count.get()) as f64;
        return Measurement {
            cpu_total_millis: cpu_total_millis(),
            memory_total_mib: total.map(|kib| (kib / 1024.0) as u64),
            memory_used_mib: total
                .zip(free)
                .map(|(total, free)| ((total - free).max(0.0) / 1024.0) as u64),
            cpu_used_millis: load.map(|percent| (percent / 100.0 * cores * 1000.0) as u64),
            uptime_seconds: None,
            disk_total_bytes: disk_total.map(|bytes| bytes as u64),
            disk_free_bytes: disk_free.map(|bytes| bytes as u64),
            io_pressure: None,
        };
    }
    #[allow(unreachable_code)]
    Measurement {
        cpu_total_millis: cpu_total_millis(),
        ..Measurement::default()
    }
}

/// The memory the kernel says new work can have without swapping, in MiB
/// (#414). Unknown elsewhere than on Linux, where Docker runs in a virtual
/// machine with a memory of its own.
pub(crate) fn memory_available_mib() -> Option<u64> {
    #[cfg(target_os = "linux")]
    return meminfo_kib(
        &std::fs::read_to_string("/proc/meminfo").ok()?,
        "MemAvailable:",
    )
    .map(|kib| kib / 1024);
    #[cfg(not(target_os = "linux"))]
    None
}

/// Runs one PowerShell expression and returns its trimmed output.
#[cfg(target_os = "windows")]
fn powershell(script: &str) -> Option<String> {
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Active, wired and compressed pages: memory the system can't reclaim.
#[cfg(target_os = "macos")]
fn vm_stat_used_mib(output: &str) -> Option<u64> {
    let page = output
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    let pages = |name: &str| {
        output
            .lines()
            .find(|line| line.starts_with(name))
            .and_then(|line| line.rsplit(':').next())
            .and_then(|value| value.trim().trim_end_matches('.').parse::<u64>().ok())
    };
    let used = pages("Pages active")?
        + pages("Pages wired down")?
        + pages("Pages occupied by compressor").unwrap_or(0);
    Some(used * page / (1024 * 1024))
}

fn millis(load: &str) -> Option<u64> {
    load.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| (value * 1000.0) as u64)
}

pub fn root_domain(name: &str, measurement: Measurement) -> anyhow::Result<ObservedDomain> {
    let cpu_millis = measurement
        .cpu_total_millis
        .map(BrowserUint53::new)
        .transpose()?;
    Ok(ObservedDomain {
        local_key: UpstreamText::new(ROOT_DOMAIN)?,
        known_id: None,
        parent_local_key: None,
        kind: DomainKind::Physical,
        name: UpstreamText::new(name)?,
        runtime_identity: None,
        capacity: ObservedCapacity {
            cpu_millis,
            memory_mib: measurement
                .memory_total_mib
                .map(BrowserUint53::new)
                .transpose()?,
            disk_bytes: measurement
                .disk_total_bytes
                .map(BrowserUint53::new)
                .transpose()?,
        },
    })
}

pub fn root_sample(
    observed_at: WireTimestamp,
    measurement: Measurement,
) -> anyhow::Result<ObservedSample> {
    let known = measurement.memory_used_mib.is_some()
        || measurement.cpu_used_millis.is_some()
        || measurement.disk_free_bytes.is_some();
    Ok(ObservedSample {
        domain_local_key: UpstreamText::new(ROOT_DOMAIN)?,
        observed_at,
        coverage: if known {
            SampleCoverage::Partial
        } else {
            SampleCoverage::Unknown
        },
        cpu_used_millis: measurement
            .cpu_used_millis
            .map(BrowserUint53::new)
            .transpose()?,
        memory_used_mib: measurement
            .memory_used_mib
            .map(BrowserUint53::new)
            .transpose()?,
        disk_free_bytes: measurement
            .disk_free_bytes
            .map(BrowserUint53::new)
            .transpose()?,
        uptime_seconds: measurement
            .uptime_seconds
            .map(BrowserUint53::new)
            .transpose()?,
        io_pressure: measurement.io_pressure,
        // The disk rates come from the supervisor's `DiskIoReader`, which
        // keeps the baseline they need.
        io_disks: Vec::new(),
    })
}

/// Reads `/proc/pressure/io` (#363) in hundredths of a percent: `some` (some
/// task stalled on I/O) and `full` (every non-idle task stalled), each over
/// 10 s, 60 s and 300 s. `None` when the text is not a whole reading (no
/// file, a kernel without PSI): unknown, which an idle host's 0.00 is not.
pub fn parse_io_pressure(text: &str) -> Option<ObservedIoPressure> {
    let line = |kind: &str| -> Option<[BasisPoints; 3]> {
        let fields = text
            .lines()
            .find_map(|line| line.strip_prefix(kind)?.strip_prefix(' '))?;
        let average = |name: &str| {
            fields
                .split_whitespace()
                .find_map(|field| field.strip_prefix(name)?.strip_prefix('='))
                .and_then(percent_basis_points)
        };
        Some([average("avg10")?, average("avg60")?, average("avg300")?])
    };
    let [some_avg10, some_avg60, some_avg300] = line("some")?;
    let [full_avg10, full_avg60, full_avg300] = line("full")?;
    Some(ObservedIoPressure {
        some_avg10_basis_points: some_avg10,
        some_avg60_basis_points: some_avg60,
        some_avg300_basis_points: some_avg300,
        full_avg10_basis_points: full_avg10,
        full_avg60_basis_points: full_avg60,
        full_avg300_basis_points: full_avg300,
    })
}

/// A percentage as the kernel prints it (`12.34`) in hundredths of a
/// percent, read exactly rather than through a float. Digits past the
/// second decimal are dropped.
fn percent_basis_points(value: &str) -> Option<BasisPoints> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let hundredths = fraction
        .bytes()
        .chain(std::iter::repeat(b'0'))
        .take(2)
        .fold(0_u64, |total, digit| total * 10 + u64::from(digit - b'0'));
    let whole = whole.parse::<u64>().ok()?;
    BasisPoints::new(whole.checked_mul(100)?.checked_add(hundredths)?.min(10_000)).ok()
}

/// How long after its baseline a `/proc/diskstats` reading must be to give
/// rates. The agent builds a sample for an inventory and for the heartbeat
/// that follows it milliseconds later; a rate over that would be noise.
pub const DISK_IO_MIN_INTERVAL: Duration = Duration::from_secs(5);

/// One disk's cumulative counters from `/proc/diskstats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiskCounters {
    /// Reads and writes completed.
    completed: u64,
    /// Milliseconds spent on them, queue included.
    io_millis: u64,
    /// Milliseconds the disk had I/O in flight (`io_ticks`).
    busy_millis: u64,
}

impl DiskCounters {
    /// The counters of one `/proc/diskstats` line: `major minor name` and the
    /// kernel's fields after it, of which these are the first ten.
    fn parse(fields: &[&str]) -> Option<Self> {
        let field = |index: usize| fields.get(index)?.parse::<u64>().ok();
        Some(Self {
            completed: field(3)?.checked_add(field(7)?)?,
            io_millis: field(6)?.checked_add(field(10)?)?,
            busy_millis: field(12)?,
        })
    }
}

/// The latency and use of the disks the agent tracks (#363), from two
/// readings of `/proc/diskstats`: each disk's await (the mean time an I/O
/// took, in microseconds) and util (the share of the interval it was busy,
/// in hundredths of a percent, at most 100.00 %).
///
/// The supervisor owns one, and only building a sample reads it. A reading
/// sooner than [`DISK_IO_MIN_INTERVAL`] after the baseline answers the last
/// rates and keeps the baseline. The first reading gives none, and a disk
/// whose counters went backwards (a reset, a replaced device) or that is
/// gone gives none until the next interval: unknown, never 0.
#[derive(Debug, Clone, Default)]
pub struct DiskIoReader {
    /// The whole disks to report, as `/proc/diskstats` names them.
    devices: Vec<String>,
    baseline: Option<(Instant, HashMap<String, DiskCounters>)>,
    last: Vec<ObservedDiskIo>,
}

impl DiskIoReader {
    /// A reader of `devices` (whole disks, such as `sda` or `nvme0n1`); a
    /// partition or any other disk in `/proc/diskstats` is ignored.
    pub fn new(devices: Vec<String>) -> Self {
        Self {
            devices,
            baseline: None,
            last: Vec::new(),
        }
    }

    /// A reader of the disks behind Docker's data root and the runner
    /// workspaces on this host (Linux); of none elsewhere.
    pub fn for_host() -> Self {
        Self::new(workspace_disks(Path::new("/")))
    }

    /// The rates since the baseline, given `diskstats` (the text of
    /// `/proc/diskstats`) read at `at`.
    pub fn read(&mut self, at: Instant, diskstats: &str) -> Vec<ObservedDiskIo> {
        if let Some((since, _)) = &self.baseline {
            if at.saturating_duration_since(*since) < DISK_IO_MIN_INTERVAL {
                return self.last.clone();
            }
        }
        let current: HashMap<String, DiskCounters> = diskstats
            .lines()
            .filter_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let device = *fields.get(2)?;
                if !self.devices.iter().any(|tracked| tracked == device) {
                    return None;
                }
                Some((device.to_owned(), DiskCounters::parse(&fields)?))
            })
            .collect();
        let rates = match &self.baseline {
            None => Vec::new(),
            Some((since, before)) => {
                let elapsed_millis = at.saturating_duration_since(*since).as_millis();
                self.devices
                    .iter()
                    .filter_map(|device| {
                        disk_rates(
                            device,
                            before.get(device)?,
                            current.get(device)?,
                            elapsed_millis,
                        )
                    })
                    .collect()
            }
        };
        self.baseline = Some((at, current));
        self.last.clone_from(&rates);
        rates
    }

    /// Reads `/proc/diskstats` now. Nothing to read when the reader tracks
    /// no disk.
    pub fn sample(&mut self) -> Vec<ObservedDiskIo> {
        if self.devices.is_empty() {
            return Vec::new();
        }
        let text = std::fs::read_to_string("/proc/diskstats").unwrap_or_default();
        self.read(Instant::now(), &text)
    }
}

/// One disk's rates between two readings `elapsed_millis` apart; `None` when
/// a counter went backwards.
fn disk_rates(
    device: &str,
    before: &DiskCounters,
    after: &DiskCounters,
    elapsed_millis: u128,
) -> Option<ObservedDiskIo> {
    let completed = after.completed.checked_sub(before.completed)?;
    let io_millis = after.io_millis.checked_sub(before.io_millis)?;
    let busy_millis = after.busy_millis.checked_sub(before.busy_millis)?;
    let await_micros = if completed == 0 {
        None
    } else {
        Some(
            BrowserUint53::new(
                u64::try_from(u128::from(io_millis) * 1_000 / u128::from(completed)).ok()?,
            )
            .ok()?,
        )
    };
    let util = (u128::from(busy_millis) * 10_000 / elapsed_millis.max(1)).min(10_000);
    Some(ObservedDiskIo {
        device: UpstreamText::new(device).ok()?,
        await_micros,
        util_basis_points: BasisPoints::new(u64::try_from(util).ok()?).ok()?,
    })
}

/// Docker's default data root, which holds its images, containers and
/// volumes.
#[cfg(target_os = "linux")]
const DOCKER_DATA_ROOT: &str = "/var/lib/docker";

/// How many overlays, each on another's upper folder, are followed to a disk.
/// The kernel stacks two; the bound ends a lookup that leads back to itself.
#[cfg(target_os = "linux")]
const MAX_OVERLAYS: usize = 4;

/// One line of `/proc/self/mountinfo`: `ID PARENT MAJOR:MINOR ROOT
/// MOUNT-POINT OPTIONS [TAGS] - TYPE SOURCE SUPER-OPTIONS`.
#[cfg(target_os = "linux")]
struct Mount<'a> {
    id: &'a str,
    /// The mount this one is on, whose ID the table may not have.
    parent: &'a str,
    /// `MAJOR:MINOR`.
    number: &'a str,
    point: PathBuf,
    kind: &'a str,
    source: PathBuf,
    options: &'a str,
}

#[cfg(target_os = "linux")]
impl<'a> Mount<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let (mount, filesystem) = line.split_once(" - ")?;
        let mut mount = mount.split(' ');
        let mut filesystem = filesystem.split(' ');
        Some(Self {
            id: mount.next()?,
            parent: mount.next()?,
            number: mount.next()?,
            point: unescaped(mount.nth(1)?),
            kind: filesystem.next()?,
            source: unescaped(filesystem.next()?),
            options: filesystem.next()?,
        })
    }

    fn depth(&self) -> usize {
        self.point.components().count()
    }

    /// The folder an overlay writes to.
    fn overlay_upper(&self) -> Option<PathBuf> {
        self.options
            .split(',')
            .find_map(|option| option.strip_prefix("upperdir="))
            .map(unescaped)
            .filter(|upper| upper.is_absolute())
    }

    /// The whole disk of a mount whose source is a device, such as
    /// `/dev/nvme0n1p2` or `/dev/mapper/vg-data`.
    fn disk(&self, root: &Path) -> Option<String> {
        whole_disk(&root.join("sys/dev/block").join(self.number)).or_else(|| {
            // `/dev/mapper/NAME` is a link to `/dev/dm-N`, the name `/sys` has.
            let source = self.source.starts_with("/dev").then_some(&self.source)?;
            let node = std::fs::canonicalize(under(root, source)).ok()?;
            whole_disk(&root.join("sys/class/block").join(node.file_name()?))
        })
    }
}

/// A path as `/proc/self/mountinfo` writes it, where a space, tab, newline or
/// backslash is `\` and three octal digits.
#[cfg(target_os = "linux")]
fn unescaped(field: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let escaped = after
            .split_at_checked(3)
            .filter(|_| first == b'\\')
            .and_then(|(digits, after)| {
                let digits = std::str::from_utf8(digits).ok()?;
                Some((u8::from_str_radix(digits, 8).ok()?, after))
            });
        let (byte, after) = escaped.unwrap_or((first, after));
        bytes.push(byte);
        rest = after;
    }
    std::ffi::OsString::from_vec(bytes).into()
}

/// `path` without links, as mount points are written. The part the agent may
/// not reach stays as it is.
#[cfg(target_os = "linux")]
fn resolved(root: &Path, path: &Path) -> Option<PathBuf> {
    let real_root = std::fs::canonicalize(root).ok()?;
    path.ancestors().find_map(|known| {
        let real = std::fs::canonicalize(under(root, known)).ok()?;
        let rest = path.strip_prefix(known).ok()?;
        Some(
            Path::new("/")
                .join(real.strip_prefix(&real_root).ok()?)
                .join(rest),
        )
    })
}

/// The mount `path` (one without links) is on, found as the kernel walks to
/// it: from the root's mount, always on to the first mount on the way that is
/// on the current one. A deeper mount that a later one over its parent folder
/// hides is thus never reached, in whatever order the table lists them.
#[cfg(target_os = "linux")]
fn mount_of<'a>(mounts: &'a [Mount<'a>], path: &Path) -> Option<&'a Mount<'a>> {
    let over: Vec<&Mount<'_>> = mounts
        .iter()
        .filter(|mount| path.starts_with(&mount.point))
        .collect();
    // The first mount of all can be listed as its own parent.
    let on =
        |mount: &Mount<'_>, other: &Mount<'_>| mount.parent == other.id && mount.id != other.id;
    let mut current = *over
        .iter()
        .filter(|mount| !mounts.iter().any(|other| on(mount, other)))
        .min_by_key(|mount| mount.depth())?;
    // Bounded, should the table's IDs ever lead round in a circle.
    for _ in 0..over.len() {
        let next = over.iter().filter(|mount| on(mount, current));
        match next.min_by_key(|mount| mount.depth()) {
            Some(next) => current = next,
            None => break,
        }
    }
    Some(current)
}

/// The name of `/sys`'s block device `block`, or of the disk a partition is on
/// (util is a whole-disk measure).
#[cfg(target_os = "linux")]
fn whole_disk(block: &Path) -> Option<String> {
    let block = std::fs::canonicalize(block).ok()?;
    let disk = if block.join("partition").exists() {
        block.parent()?
    } else {
        &block
    };
    Some(disk.file_name()?.to_str()?.to_owned())
}

/// Docker's data root: `data-root` in `/etc/docker/daemon.json`, else the
/// default. Read from the file rather than asked of Docker, which can hang on
/// a saturated disk. The file can hold secrets (a proxy's password), so
/// nothing else in it is kept, and a warning says only that it is of no use:
/// not even the parser's error, which quotes values.
#[cfg(target_os = "linux")]
fn docker_data_root(root: &Path) -> PathBuf {
    #[derive(serde::Deserialize)]
    struct DaemonConfig {
        #[serde(rename = "data-root")]
        data_root: Option<PathBuf>,
    }
    let default = || PathBuf::from(DOCKER_DATA_ROOT);
    let problem = match std::fs::read(root.join("etc/docker/daemon.json")) {
        Err(error) if error.kind() == ErrorKind::NotFound => return default(),
        Err(error) => error.kind().to_string(),
        Ok(text) => {
            match serde_json::from_slice::<DaemonConfig>(&text).map(|config| config.data_root) {
                Ok(None) => return default(),
                // Docker takes an empty one for none.
                Ok(Some(path)) if path.as_os_str().is_empty() => return default(),
                Ok(Some(path)) if path.is_absolute() => return path,
                _ => "no JSON object, or its data-root is no absolute path".to_owned(),
            }
        }
    };
    tracing::warn!(
        problem,
        "can't use /etc/docker/daemon.json; taking {DOCKER_DATA_ROOT} for Docker's data root, so the I/O readings may name the wrong disk"
    );
    default()
}

/// Whether a lookup failed only because the agent may not enter a folder on
/// the way: what it looked for may well be there.
#[cfg(target_os = "linux")]
fn out_of_reach(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::PermissionDenied
}

/// The whole disks behind Docker's data root and the runner workspaces
/// (`SHARED_WORK_ROOT`), each once, as `/proc/diskstats` names them. A work
/// folder that doesn't exist yet counts as its nearest existing parent, whose
/// disk it will be created on; a data root that doesn't exist (a machine
/// without Docker) adds none, and neither does a folder with no disk (a tmpfs,
/// a network share). Every host file is read under `root`: `/`, or a test's
/// folder.
#[cfg(target_os = "linux")]
pub fn workspace_disks(root: &Path) -> Vec<String> {
    let work = Path::new(gridops_core::fleet::SHARED_WORK_ROOT)
        .ancestors()
        .find(|path| {
            std::fs::metadata(under(root, path)).map_or_else(|error| out_of_reach(&error), |_| true)
        });
    let mut disks = Vec::new();
    for disk in [
        backing_disk(root, &docker_data_root(root)),
        work.and_then(|path| backing_disk(root, path)),
    ]
    .into_iter()
    .flatten()
    {
        if !disks.contains(&disk) {
            disks.push(disk);
        }
    }
    disks.truncate(gridops_core::fleet::protocol::inventory::MAX_SAMPLE_DISKS);
    disks
}

#[cfg(not(target_os = "linux"))]
pub fn workspace_disks(_root: &Path) -> Vec<String> {
    Vec::new()
}

/// The host's absolute `path` under `root`.
#[cfg(target_os = "linux")]
fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// The whole disk behind `path`: its filesystem's device, found through
/// `/sys/dev/block/MAJOR:MINOR`. A filesystem whose device number `/sys`
/// doesn't have (btrfs, an overlay), or a folder the agent may not reach, names
/// the device its mount comes from. `None` when `path` doesn't exist.
#[cfg(target_os = "linux")]
fn backing_disk(root: &Path, path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    // One mount point that isn't UTF-8 must not cost the others.
    let table = std::fs::read(root.join("proc/self/mountinfo")).unwrap_or_default();
    let table = String::from_utf8_lossy(&table);
    let mounts: Vec<Mount<'_>> = table.lines().filter_map(Mount::parse).collect();
    let mut path = path.to_path_buf();
    for _ in 0..=MAX_OVERLAYS {
        match std::fs::metadata(under(root, &path)) {
            Ok(metadata) => {
                let device = metadata.dev();
                // glibc's `major` and `minor` of a `dev_t`.
                let major = ((device >> 32) & 0xffff_f000) | ((device >> 8) & 0x0000_0fff);
                let minor = ((device >> 12) & 0xffff_ff00) | (device & 0x0000_00ff);
                let number = format!("sys/dev/block/{major}:{minor}");
                if let Some(disk) = whole_disk(&root.join(number)) {
                    return Some(disk);
                }
            }
            Err(error) if out_of_reach(&error) => {}
            Err(_) => return None,
        }
        let mount = mount_of(&mounts, &resolved(root, &path)?)?;
        if mount.kind != "overlay" {
            return mount.disk(root);
        }
        path = mount.overlay_upper()?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(
        clippy::needless_update,
        reason = "#363: the measurement gains I/O fields, which stay unknown here"
    )]
    fn disk_reaches_the_domain_budget_and_the_sample() -> anyhow::Result<()> {
        use gridops_core::fleet::protocol::primitives::WireTimestamp as Timestamp;
        let measurement = Measurement {
            cpu_total_millis: Some(2000),
            memory_total_mib: Some(1024),
            memory_used_mib: Some(512),
            cpu_used_millis: Some(1000),
            uptime_seconds: Some(60),
            disk_total_bytes: Some(1_000_000_000_000),
            disk_free_bytes: Some(400_000_000_000),
            // #363: no I/O reading, whichever fields it gains.
            ..Measurement::default()
        };
        let domain = root_domain("io", measurement)?;
        assert_eq!(
            domain.capacity.cpu_millis.map(|value| value.get()),
            Some(2000)
        );
        assert_eq!(
            domain.capacity.disk_bytes.map(|value| value.get()),
            Some(1_000_000_000_000)
        );
        let sample = root_sample(
            Timestamp::from_millis(1).map_err(|_| anyhow::anyhow!("timestamp out of range"))?,
            measurement,
        )?;
        assert_eq!(
            sample.disk_free_bytes.map(|value| value.get()),
            Some(400_000_000_000)
        );
        assert_eq!(sample.coverage, SampleCoverage::Partial);
        Ok(())
    }
}
