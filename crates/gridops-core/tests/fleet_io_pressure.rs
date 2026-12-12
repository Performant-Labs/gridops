//! #362 (gridops#352): a host sample's I/O, on the agent's wire.
//!
//! An agent's root sample may carry `io`: the host's I/O pressure, read from
//! `/proc/pressure/io`, and the await and utilisation of each disk that backs
//! Docker and the runner workspaces. The contract these tests fix:
//!
//! ```json
//! "io": {
//!   "pressure": {
//!     "some": {"avg10": 2310, "avg60": 1875, "avg300": 1420},
//!     "full": {"avg10": 812, "avg60": 701, "avg300": 650}
//!   },
//!   "disks": [{"device": "nvme0n1", "await_micros": 13400, "util_hundredths": 7900}]
//! }
//! ```
//!
//! - The PSI averages and `util_hundredths` are hundredths of a percent, so
//!   0 to 10000 (`/proc` prints two decimals, so nothing is lost).
//! - `await_micros` is the mean time an I/O completed in the interval took,
//!   in microseconds, and `null` when none completed.
//! - `device` is the kernel's block device name.
//! - `pressure` is `null` where the kernel exposes no PSI.
//! - `io` is absent when the agent measured no I/O, as an older agent's
//!   sample is: the server accepts that (server-first deploy order), and a
//!   sample without it serializes without an `io` key, so a report's wire
//!   form and inventory digest are what they were before #362.
//!
//! These go through `HeartbeatRequest`, the agent's periodic payload, as JSON
//! only, so they pin the wire and not the Rust types behind it.

use anyhow::{Context as _, Result};
use gridops_core::fleet::protocol::inventory::HeartbeatRequest;
use serde_json::{Value, json};

/// A heartbeat carrying one root sample: the agent's payload as an older
/// agent sends it, before `io` is added.
fn heartbeat() -> Value {
    json!({
        "request_id": "6f1c2d3e-4a5b-4c6d-8e7f-8091a2b3c4d5",
        "host_epoch": 1,
        "control_plane_incarnation": "7a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d",
        "authority_session_id": "8b3c4d5e-6f7a-4b8c-9d0e-1f2a3b4c5d6e",
        "boot_id": "io-pressure-boot",
        "heartbeat_sequence": 7,
        "observed_at": "2026-12-01T10:00:05.000Z",
        "samples": [{
            "domain_local_key": "root",
            "observed_at": "2026-12-01T10:00:00.000Z",
            "coverage": "partial",
            "cpu_used_millis": 900,
            "memory_used_mib": 4096,
            "disk_free_bytes": 400_000_000_000_i64,
            "uptime_seconds": 86_400
        }]
    })
}

/// The loaded host of #352: `full avg300` 6.5%, its `NVMe` disk at 13.4 ms
/// await and 79% busy, and a second disk that completed no I/O in the
/// interval (no await to report).
fn loaded_io() -> Value {
    json!({
        "pressure": {
            "some": {"avg10": 2310, "avg60": 1875, "avg300": 1420},
            "full": {"avg10": 812, "avg60": 701, "avg300": 650}
        },
        "disks": [
            {"device": "nvme0n1", "await_micros": 13_400, "util_hundredths": 7900},
            {"device": "sda", "await_micros": null, "util_hundredths": 0}
        ]
    })
}

fn with_io(io: Value) -> Value {
    let mut body = heartbeat();
    body["samples"][0]["io"] = io;
    body
}

fn parse(body: &Value) -> Result<HeartbeatRequest, serde_json::Error> {
    serde_json::from_value::<HeartbeatRequest>(body.clone())
}

#[test]
fn a_sample_with_io_pressure_and_disk_latency_is_accepted_and_keeps_every_value() -> Result<()> {
    let body = with_io(loaded_io());
    let parsed = parse(&body).map_err(|error| {
        anyhow::anyhow!(
            "the server must accept a sample's `io` (pressure and per-disk await and util): {error}"
        )
    })?;
    assert_eq!(
        serde_json::to_value(parsed)?,
        body,
        "every I/O value must survive the wire unchanged"
    );

    // Without PSI (an older kernel, or none at all) the pressure is null and
    // the disks still report; and an agent that found no disk reports none.
    for io in [
        json!({"pressure": null, "disks": [{"device": "vda", "await_micros": 900, "util_hundredths": 1200}]}),
        json!({"pressure": loaded_io()["pressure"].clone(), "disks": []}),
    ] {
        let body = with_io(io);
        let parsed = parse(&body).map_err(|error| anyhow::anyhow!("{body}: {error}"))?;
        assert_eq!(serde_json::to_value(parsed)?, body);
    }
    Ok(())
}

#[test]
fn a_sample_without_io_is_accepted_and_serializes_without_an_io_key() -> Result<()> {
    // Server-first: an agent from before #362 sends no `io`, and the server
    // must keep accepting it. An agent that measured nothing must not add
    // `"io": null` either: that would change the wire an older server reads
    // (it denies unknown fields) and every report's inventory digest.
    let body = heartbeat();
    let parsed = parse(&body).context("an older agent's sample is accepted")?;
    let wire = serde_json::to_value(parsed)?;
    assert_eq!(wire, body);
    assert!(
        wire["samples"][0].get("io").is_none(),
        "a sample with no I/O carries no `io` key: {wire}"
    );
    Ok(())
}

#[test]
fn io_values_outside_their_range_are_rejected() -> Result<()> {
    // The bounds themselves are accepted: 100.00% pressure, a disk 100% busy.
    let mut boundary = loaded_io();
    boundary["pressure"]["full"]["avg10"] = json!(10_000);
    boundary["disks"][0]["util_hundredths"] = json!(10_000);
    let body = with_io(boundary);
    parse(&body).map_err(|error| {
        anyhow::anyhow!("100.00% pressure and a disk 100% busy are valid readings: {error}")
    })?;

    let mut cases: Vec<(&str, Value)> = Vec::new();
    let mut over = loaded_io();
    over["pressure"]["full"]["avg300"] = json!(10_001);
    cases.push(("a pressure average over 100.00%", over));
    let mut over = loaded_io();
    over["pressure"]["some"]["avg10"] = json!(10_001);
    cases.push(("a `some` pressure average over 100.00%", over));
    let mut over = loaded_io();
    over["disks"][0]["util_hundredths"] = json!(10_001);
    cases.push(("a disk more than 100% busy", over));
    let mut nameless = loaded_io();
    nameless["disks"][0]["device"] = json!("");
    cases.push(("a disk with no device name", nameless));
    let mut many = loaded_io();
    many["disks"] = Value::Array(
        (0..65)
            .map(|index| {
                json!({"device": format!("loop{index}"), "await_micros": 100, "util_hundredths": 1})
            })
            .collect(),
    );
    cases.push(("65 disks in one sample", many));

    for (case, io) in cases {
        let body = with_io(io);
        assert!(
            parse(&body).is_err(),
            "{case} must be rejected at the wire, before it is stored"
        );
    }
    Ok(())
}
