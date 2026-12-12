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
