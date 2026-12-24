//! #363 (gridops#352), A ruling 2: the agent's I/O readings, as pure
//! functions on fixture text.
//!
//! - `probe::parse_io_pressure` reads `/proc/pressure/io` into the wire's
//!   `io_pressure` object: hundredths of a percent.
//! - `probe::DiskIoReader` turns two readings of `/proc/diskstats` into each
//!   tracked disk's await (microseconds) and util (hundredths of a percent,
//!   at most 100.00 %). Its first reading gives no rates, a reading too soon
//!   after the last one gives the last rates and keeps the baseline, and a
//!   counter that went backwards or a disk that is gone gives none for that
//!   disk: unknown, never 0.
//!
//! The values are compared as JSON, so any type that serializes as the wire's
//! objects will do.

use std::time::{Duration, Instant};

use anyhow::Result;
use gridops_host_agent::probe::{DiskIoReader, parse_io_pressure};
use serde_json::{Value, json};

/// One `/proc/diskstats` line in the kernel's 20-field form. The discard and
/// flush counters are 0, so await is the same whether they count or not.
fn line(
    major_minor: &str,
    device: &str,
    reads: u64,
    read_ms: u64,
    writes: u64,
    write_ms: u64,
    io_ms: u64,
) -> String {
    format!(
        "{major_minor} {device} {reads} 0 {sectors} {read_ms} {writes} 0 {written} {write_ms} 0 {io_ms} {weighted} 0 0 0 0 0 0",
        sectors = reads * 8,
        written = writes * 8,
        weighted = read_ms + write_ms,
    )
}

fn diskstats(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| ["   ", line, "\n"].concat())
        .collect()
}

fn rates(reader: &mut DiskIoReader, at: Instant, text: &str) -> Result<Value> {
    Ok(serde_json::to_value(reader.read(at, text))?)
}

/// The devices `value` (a list of disk rates) names, in its order.
fn devices(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|disks| {
            disks
                .iter()
                .filter_map(|disk| disk["device"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn disk<'a>(value: &'a Value, device: &str) -> Option<&'a Value> {
    value
        .as_array()?
        .iter()
        .find(|disk| disk["device"] == device)
}

#[test]
fn the_io_pressure_file_reads_as_hundredths_of_a_percent() -> Result<()> {
    let text = "some avg10=12.34 avg60=8.50 avg300=7.01 total=123456789\n\
                full avg10=6.78 avg60=6.50 avg300=100.00 total=98765432\n";
    assert_eq!(
        serde_json::to_value(parse_io_pressure(text))?,
        json!({
            "some_avg10_basis_points": 1234, "some_avg60_basis_points": 850, "some_avg300_basis_points": 701,
            "full_avg10_basis_points": 678, "full_avg60_basis_points": 650, "full_avg300_basis_points": 10000
        })
    );
    // An idle host reads 0, which is known: not the same as no reading.
    let idle = "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n\
                full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
    assert_eq!(
        serde_json::to_value(parse_io_pressure(idle))?["full_avg300_basis_points"],
        json!(0)
    );
    // No file (a kernel without PSI) or one it can't read: unknown.
    for unreadable in [
        "",
        "garbage\n",
        "some avg10=x avg60=1.00 avg300=1.00 total=1\n",
    ] {
        assert_eq!(
            serde_json::to_value(parse_io_pressure(unreadable))?,
            Value::Null,
            "{unreadable:?}"
        );
    }
    Ok(())
}

#[test]
fn a_disks_await_and_util_come_from_two_readings_and_only_from_the_disks_it_tracks() -> Result<()> {
    let start = Instant::now();
    let mut reader = DiskIoReader::new(vec!["sda".to_owned(), "nvme0n1".to_owned()]);

    // The first reading is the baseline: no rates yet.
    let first = diskstats(&[
        line("8 0", "sda", 1_000, 5_000, 2_000, 20_000, 100_000),
        line("8 1", "sda1", 900, 4_000, 1_900, 19_000, 90_000),
        line("8 16", "sdb", 50, 50, 50, 50, 50),
        line("259 0", "nvme0n1", 10, 10, 10, 10, 500),
    ]);
    assert_eq!(rates(&mut reader, start, &first)?, json!([]));

    // 10 s later, sda completed 2 000 I/Os in 26 000 ms (13 ms each) and was
    // busy 7 800 ms of the 10 000 (78.00 %). nvme0n1 did nothing: busy 0 %,
    // and with no I/O completed its await is unknown, not 0. The partition
    // and the untracked disk are not reported.
    let second = diskstats(&[
        line("8 0", "sda", 1_500, 7_000, 3_500, 44_000, 107_800),
        line("8 1", "sda1", 1_400, 6_000, 3_400, 43_000, 97_000),
        line("8 16", "sdb", 5_000, 5_000, 5_000, 5_000, 9_000),
        line("259 0", "nvme0n1", 10, 10, 10, 10, 500),
    ]);
    let after = rates(&mut reader, start + Duration::from_secs(10), &second)?;
    let mut reported = devices(&after);
    reported.sort();
    assert_eq!(reported, ["nvme0n1", "sda"], "{after}");
    assert_eq!(
        disk(&after, "sda"),
        Some(&json!({"device": "sda", "await_micros": 13_000, "util_basis_points": 7_800}))
    );
    let idle = disk(&after, "nvme0n1");
    assert_eq!(idle.map(|disk| &disk["util_basis_points"]), Some(&json!(0)));
    assert!(
        idle.and_then(|disk| disk.get("await_micros"))
            .is_none_or(Value::is_null),
        "a disk with no I/O has no await: {idle:?}"
    );

    // A reading 1 s later is too soon to be a rate: it answers the last rates
    // and does not move the baseline.
    let soon = diskstats(&[
        line("8 0", "sda", 1_600, 7_100, 3_600, 45_000, 108_800),
        line("259 0", "nvme0n1", 10, 10, 10, 10, 500),
    ]);
    assert_eq!(
        rates(&mut reader, start + Duration::from_secs(11), &soon)?,
        after
    );

    // 10 s after the baseline (not 9 s after the early reading): sda did
    // 2 000 I/Os in 6 000 ms (3 ms each) and was busy 3 000 ms (30.00 %).
    // From the early reading it would read 2 722 µs and 22.22 %.
    let later = diskstats(&[
        line("8 0", "sda", 2_500, 9_000, 4_500, 48_000, 110_800),
        line("259 0", "nvme0n1", 10, 10, 10, 10, 500),
    ]);
    let later = rates(&mut reader, start + Duration::from_secs(20), &later)?;
    assert_eq!(
        disk(&later, "sda"),
        Some(&json!({"device": "sda", "await_micros": 3_000, "util_basis_points": 3_000}))
    );

    // A counter that went backwards (a reset, a replaced device) gives no
    // rates for that disk; a disk that is gone gives none either.
    let backwards = diskstats(&[line("8 0", "sda", 10, 10, 10, 10, 10)]);
    let backwards = rates(&mut reader, start + Duration::from_secs(30), &backwards)?;
    assert_eq!(devices(&backwards), Vec::<String>::new(), "{backwards}");
    Ok(())
}

#[test]
fn a_disk_busier_than_the_interval_reads_as_one_hundred_percent() -> Result<()> {
    let start = Instant::now();
    let mut reader = DiskIoReader::new(vec!["sda".to_owned()]);
    let first = diskstats(&[line("8 0", "sda", 0, 0, 0, 0, 0)]);
    assert_eq!(rates(&mut reader, start, &first)?, json!([]));
    // The kernel's io_ticks can run ahead of the agent's clock.
    let second = diskstats(&[line("8 0", "sda", 100, 100, 100, 100, 12_000)]);
    let after = rates(&mut reader, start + Duration::from_secs(10), &second)?;
    assert_eq!(
        disk(&after, "sda").map(|disk| &disk["util_basis_points"]),
        Some(&json!(10_000))
    );
    Ok(())
}

/// #374: which disks the agent tracks, from a host's files laid out in a
/// temporary folder: `/etc/docker/daemon.json`, `/proc/self/mountinfo`,
/// `/sys` and `/dev`. Every folder in it is really on the test machine's own
/// filesystem, so a device number tells nothing apart until
/// [`Host::numbered`] gives it a disk: like btrfs, whose numbers `/sys` does
/// not know.
#[cfg(target_os = "linux")]
mod workspace_disks {
    use std::{
        fs, io,
        os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
        path::{Path, PathBuf},
        sync::{Arc, Mutex, PoisonError},
    };

    use anyhow::Result;
    use gridops_core::fleet::SHARED_WORK_ROOT;
    use gridops_host_agent::probe;

    const DOCKER: &str = "/var/lib/docker";
    const DAEMON_JSON: &str = "/etc/docker/daemon.json";

    struct Host {
        root: tempfile::TempDir,
    }

    impl Host {
        /// A host with the disks `sda` (`sda1`, `sda2`), `nvme0n1`
        /// (`nvme0n1p1`) and the device-mapper volume `dm-0`
        /// (`/dev/mapper/vg-data`), and no folder or mount yet.
        fn new() -> Result<Self> {
            let host = Self {
                root: tempfile::Builder::new().prefix("gha-disks-").tempdir()?,
            };
            host.folder("/sys/class/block")?;
            host.folder("/sys/dev/block")?;
            host.folder("/dev/mapper")?;
            host.block("sda", &["sda1", "sda2"])?;
            host.block("nvme0n1", &["nvme0n1p1"])?;
            host.block("dm-0", &[])?;
            symlink("../dm-0", host.path("/dev/mapper/vg-data"))?;
            Ok(host)
        }

        fn path(&self, path: &str) -> PathBuf {
            self.root.path().join(path.trim_start_matches('/'))
        }

        fn folder(&self, path: &str) -> Result<()> {
            Ok(fs::create_dir_all(self.path(path))?)
        }

        fn file(&self, path: &str, text: &str) -> Result<()> {
            let path = self.path(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            Ok(fs::write(path, text)?)
        }

        fn block(&self, disk: &str, partitions: &[&str]) -> Result<()> {
            let device = format!("/sys/devices/{disk}");
            self.folder(&device)?;
            self.named(disk, &device)?;
            for partition in partitions {
                let device = format!("{device}/{partition}");
                self.file(&format!("{device}/partition"), "1\n")?;
                self.named(partition, &device)?;
            }
            Ok(())
        }

        fn named(&self, name: &str, device: &str) -> Result<()> {
            self.file(&format!("/dev/{name}"), "")?;
            symlink(
                self.path(device),
                self.path(&format!("/sys/class/block/{name}")),
            )?;
            Ok(())
        }

        /// `/sys/dev/block` knows the device number of every folder here, as
        /// `device` (such as `sda/sda2`).
        fn numbered(&self, device: &str) -> Result<()> {
            let number = fs::metadata(self.root.path())?.dev();
            let (major, minor) = (rustix::fs::major(number), rustix::fs::minor(number));
            symlink(
                self.path(&format!("/sys/devices/{device}")),
                self.path(&format!("/sys/dev/block/{major}:{minor}")),
            )?;
            Ok(())
        }

        /// The mounts, in the order they were made: mount point, filesystem,
        /// source and superblock options. Each is on the deepest one before
        /// it, as the kernel numbers them.
        fn mounts(&self, mounts: &[(&str, &str, &str, &str)]) -> Result<()> {
            let lines: Vec<String> = mounts
                .iter()
                .enumerate()
                .map(|(index, (point, kind, source, options))| {
                    let id = index + 30;
                    let parent = (0..index)
                        .filter(|before| Path::new(point).starts_with(mounts[*before].0))
                        .max_by_key(|before| Path::new(mounts[*before].0).components().count())
                        .map_or(1, |before| before + 30);
                    format!(
                        "{id} {parent} 0:31 /@sub {point} rw,relatime shared:1 - {kind} {source} {options}"
                    )
                })
                .collect();
            self.file("/proc/self/mountinfo", &lines.join("\n"))
        }

        fn disks(&self) -> Vec<String> {
            probe::workspace_disks(self.root.path())
        }
    }

    /// A partition reads as its disk, both folders on it name it once, and a
    /// device number `/sys` knows is believed over the mount table.
    #[test]
    fn a_folder_on_a_block_device_names_its_whole_disk_once() -> Result<()> {
        let host = Host::new()?;
        host.folder(DOCKER)?;
        host.folder(SHARED_WORK_ROOT)?;
        host.numbered("sda/sda2")?;
        host.mounts(&[("/", "btrfs", "/dev/nvme0n1p1", "rw")])?;
        assert_eq!(host.disks(), ["sda"]);
        Ok(())
    }

    #[test]
    fn dockers_disk_is_the_one_behind_the_data_root_of_daemon_json() -> Result<()> {
        let host = Host::new()?;
        for folder in [DOCKER, SHARED_WORK_ROOT, "/srv/docker"] {
            host.folder(folder)?;
        }
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            ("/srv", "btrfs", "/dev/nvme0n1p1", "rw"),
        ])?;
        host.file(
            "/etc/docker/daemon.json",
            r#"{"log-driver": "local", "data-root": "/srv/docker", "features": {"x": true}}"#,
        )?;
        assert_eq!(host.disks(), ["nvme0n1", "sda"]);
        Ok(())
    }

    /// No file, no `data-root` in it, or one the agent can't use: Docker's
    /// default.
    #[test]
    fn dockers_disk_is_the_default_data_roots_when_daemon_json_names_none() -> Result<()> {
        for config in [
            None,
            Some("{}"),
            Some(r#"{"data-root": ""}"#),
            Some(r#"{"data-root": 7}"#),
            Some("not json"),
        ] {
            let host = Host::new()?;
            host.folder(DOCKER)?;
            host.folder(SHARED_WORK_ROOT)?;
            host.mounts(&[
                ("/", "btrfs", "/dev/sda2", "rw"),
                (DOCKER, "btrfs", "/dev/nvme0n1p1", "rw"),
            ])?;
            if let Some(config) = config {
                host.file("/etc/docker/daemon.json", config)?;
            }
            assert_eq!(host.disks(), ["nvme0n1", "sda"], "{config:?}");
        }
        Ok(())
    }

    /// btrfs, device-mapper and an overlay: the device number names no disk,
    /// so the mount the folder is on does.
    #[test]
    fn a_filesystem_sys_has_no_number_for_names_the_disk_its_mount_comes_from() -> Result<()> {
        let root = ("/", "btrfs", "/dev/sda2", "rw,subvol=/@");
        // The mounts after the root's, and Docker's disk.
        for (mounts, disk) in [
            (vec![(DOCKER, "btrfs", "/dev/nvme0n1p1", "rw")], "nvme0n1"),
            (vec![(DOCKER, "btrfs", "/dev/mapper/vg-data", "rw")], "dm-0"),
            // An overlay is where its writes go.
            (
                vec![
                    ("/media/rw", "btrfs", "/dev/nvme0n1p1", "rw"),
                    (
                        DOCKER,
                        "overlay",
                        "overlay",
                        "rw,lowerdir=/media/ro,upperdir=/media/rw/upper,workdir=/media/rw/work",
                    ),
                ],
                "nvme0n1",
            ),
            // An overlay on another ends at a disk too.
            (
                vec![
                    ("/media/rw", "btrfs", "/dev/nvme0n1p1", "rw"),
                    (
                        "/media/top",
                        "overlay",
                        "overlay",
                        "rw,upperdir=/media/rw/upper",
                    ),
                    (DOCKER, "overlay", "overlay", "rw,upperdir=/media/top/upper"),
                ],
                "nvme0n1",
            ),
            // The deepest mount, and of two on one folder the later.
            (
                vec![
                    ("/var/lib", "btrfs", "/dev/sda1", "rw"),
                    (DOCKER, "btrfs", "/dev/mapper/vg-data", "rw"),
                    (DOCKER, "btrfs", "/dev/nvme0n1p1", "rw"),
                ],
                "nvme0n1",
            ),
        ] {
            let host = Host::new()?;
            for folder in [
                DOCKER,
                SHARED_WORK_ROOT,
                "/media/rw/upper",
                "/media/top/upper",
            ] {
                host.folder(folder)?;
            }
            let mounts: Vec<_> = [root].into_iter().chain(mounts).collect();
            host.mounts(&mounts)?;
            assert_eq!(host.disks(), [disk, "sda"], "{mounts:?}");
        }
        Ok(())
    }

    /// A mount over a parent folder hides the mounts under it, however the
    /// table orders them (a copied mount namespace is numbered anew).
    #[test]
    fn a_mount_hidden_by_a_later_one_over_its_parent_names_no_disk() -> Result<()> {
        let host = Host::new()?;
        host.folder(DOCKER)?;
        host.folder(SHARED_WORK_ROOT)?;
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            (DOCKER, "btrfs", "/dev/nvme0n1p1", "rw"),
            ("/var/lib", "btrfs", "/dev/sda1", "rw"),
            ("/var/lib", "btrfs", "/dev/mapper/vg-data", "rw"),
        ])?;
        assert_eq!(host.disks(), ["dm-0"]);

        let table = fs::read_to_string(host.path("/proc/self/mountinfo"))?;
        let backwards: Vec<&str> = table.lines().rev().collect();
        host.file("/proc/self/mountinfo", &backwards.join("\n"))?;
        assert_eq!(host.disks(), ["dm-0"], "{backwards:?}");
        Ok(())
    }

    /// `/var/lib/docker` linked to a folder on another disk, a common way to
    /// move Docker.
    #[test]
    fn a_linked_data_root_names_the_disk_it_links_to() -> Result<()> {
        let host = Host::new()?;
        host.folder("/mnt/big/docker")?;
        host.folder(SHARED_WORK_ROOT)?;
        symlink("../../mnt/big/docker", host.path(DOCKER))?;
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            ("/mnt/big", "btrfs", "/dev/nvme0n1p1", "rw"),
        ])?;
        assert_eq!(host.disks(), ["nvme0n1", "sda"]);
        Ok(())
    }

    /// A folder behind one the agent may not enter is there, so it is not
    /// taken for its parent: the mount table still names its disk. (Root may
    /// enter any, and finds the same.)
    #[test]
    fn a_folder_the_agent_may_not_reach_names_the_disk_of_its_own_mount() -> Result<()> {
        let host = Host::new()?;
        host.folder("/data/private/docker")?;
        host.folder(SHARED_WORK_ROOT)?;
        host.file(DAEMON_JSON, r#"{"data-root": "/data/private/docker"}"#)?;
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            ("/data", "btrfs", "/dev/mapper/vg-data", "rw"),
            ("/data/private/docker", "btrfs", "/dev/nvme0n1p1", "rw"),
        ])?;
        let private = host.path("/data/private");
        fs::set_permissions(&private, fs::Permissions::from_mode(0o000))?;
        let disks = host.disks();
        // Before the assertion, so the folder can be removed.
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700))?;
        assert_eq!(disks, ["nvme0n1", "sda"]);
        Ok(())
    }

    /// One mount point that is not UTF-8 (a USB disk's old label) costs only
    /// itself.
    #[test]
    fn a_mount_point_that_is_not_utf8_leaves_the_others_readable() -> Result<()> {
        let host = Host::new()?;
        host.folder(DOCKER)?;
        host.folder(SHARED_WORK_ROOT)?;
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            ("/media/caf?", "vfat", "/dev/sda1", "rw"),
            (DOCKER, "btrfs", "/dev/nvme0n1p1", "rw"),
        ])?;
        let table = host.path("/proc/self/mountinfo");
        let bytes: Vec<u8> = fs::read(&table)?
            .into_iter()
            .map(|byte| if byte == b'?' { 0xe9 } else { byte })
            .collect();
        fs::write(&table, bytes)?;
        assert_eq!(host.disks(), ["nvme0n1", "sda"]);
        Ok(())
    }

    /// A machine without Docker, or whose data root isn't there, has no
    /// Docker disk: only the work folder, which the agent itself creates,
    /// counts as its parent's.
    #[test]
    fn a_data_root_that_does_not_exist_names_no_disk() -> Result<()> {
        let host = Host::new()?;
        host.folder(SHARED_WORK_ROOT)?;
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            ("/var/lib/gridops-agent", "btrfs", "/dev/nvme0n1p1", "rw"),
        ])?;
        assert_eq!(host.disks(), ["nvme0n1"]);

        host.folder(DOCKER)?;
        host.file(DAEMON_JSON, r#"{"data-root": "/srv/docker"}"#)?;
        assert_eq!(host.disks(), ["nvme0n1"], "the default is not Docker's");
        Ok(())
    }

    /// The log lines of one lookup.
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A `daemon.json` the agent can't read or use is said in the agent log,
    /// since the default may name the wrong disk; nothing in the file is.
    #[test]
    fn a_daemon_json_the_agent_cannot_use_is_logged_without_its_content() -> Result<()> {
        // The config (a folder in its place when `None`, which no account can
        // read), and whether it is worth a warning.
        for (config, warns) in [
            (None, true),
            (Some(r#"{"proxies": "hunter2""#), true),
            (Some(r#"{"data-root": ["hunter2"]}"#), true),
            (Some(r#"{"data-root": "hunter2"}"#), true),
            (Some(r#"{"proxies": "hunter2"}"#), false),
            (Some(r#"{"proxies": "hunter2", "data-root": ""}"#), false),
            (
                Some(r#"{"proxies": "hunter2", "data-root": "/srv"}"#),
                false,
            ),
        ] {
            let host = Host::new()?;
            match config {
                Some(config) => host.file(DAEMON_JSON, config)?,
                None => host.folder(DAEMON_JSON)?,
            }
            let lines = Lines::default();
            let writer = lines.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            tracing::subscriber::with_default(subscriber, || host.disks());
            let text = lines.0.lock().unwrap_or_else(PoisonError::into_inner);
            let text = String::from_utf8_lossy(&text);
            assert_eq!(
                text.contains(" WARN ") && text.contains(DAEMON_JSON),
                warns,
                "{config:?}: {text}"
            );
            assert!(!text.contains("hunter2"), "{config:?}: {text}");
        }
        Ok(())
    }

    /// A mount point is compared by folder, not by letters, and the mount
    /// table's `\040` is a space.
    #[test]
    fn a_mount_point_is_matched_by_whole_folder_names() -> Result<()> {
        let host = Host::new()?;
        host.folder("/srv/docker data")?;
        host.folder(SHARED_WORK_ROOT)?;
        host.file(
            "/etc/docker/daemon.json",
            r#"{"data-root": "/srv/docker data"}"#,
        )?;
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            ("/srv/docker\\040data", "btrfs", "/dev/nvme0n1p1", "rw"),
            ("/srv/doc", "btrfs", "/dev/mapper/vg-data", "rw"),
            ("/var/lib/gridops", "btrfs", "/dev/mapper/vg-data", "rw"),
        ])?;
        assert_eq!(host.disks(), ["nvme0n1", "sda"]);
        Ok(())
    }

    /// A folder not created yet counts as the disk it will be created on.
    #[test]
    fn a_folder_that_does_not_exist_yet_names_the_disk_of_its_nearest_parent() -> Result<()> {
        // By device number.
        let host = Host::new()?;
        host.folder("/var/lib/gridops-agent")?;
        host.numbered("sda/sda2")?;
        assert_eq!(host.disks(), ["sda"]);

        // And by mount.
        let host = Host::new()?;
        host.folder(DOCKER)?;
        host.folder("/var/lib/gridops-agent")?;
        host.mounts(&[
            ("/", "btrfs", "/dev/sda2", "rw"),
            (
                "/var/lib/gridops-agent",
                "btrfs",
                "/dev/nvme0n1p1",
                "rw,subvol=/@agent",
            ),
        ])?;
        assert_eq!(host.disks(), ["sda", "nvme0n1"]);
        Ok(())
    }

    /// A folder in memory, on the network, on a disk `/sys` doesn't list, or
    /// on an overlay whose upper folder the agent can't see names no disk
    /// rather than a wrong one, and the lookup ends.
    #[test]
    fn a_folder_with_no_disk_the_agent_can_see_names_none() -> Result<()> {
        for (kind, source, options) in [
            ("tmpfs", "tmpfs", "rw,size=1024k"),
            ("nfs4", "server:/export", "rw"),
            ("btrfs", "/dev/gone", "rw"),
            ("overlay", "overlay", "rw,upperdir=/not/here,workdir=/w"),
            ("overlay", "overlay", "rw,upperdir=/var/lib,workdir=/w"),
            ("overlay", "overlay", "ro,lowerdir=/a:/b"),
        ] {
            let host = Host::new()?;
            host.folder(DOCKER)?;
            host.folder(SHARED_WORK_ROOT)?;
            host.mounts(&[("/", kind, source, options)])?;
            assert_eq!(
                host.disks(),
                Vec::<String>::new(),
                "{kind} {source} {options}"
            );
        }
        Ok(())
    }
}
