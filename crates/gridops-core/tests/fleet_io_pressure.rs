//! #363 (gridops#352), A ruling 1: a host sample carries the host's I/O
//! pressure (`/proc/pressure/io`, some and full over 10 s, 60 s and 300 s) and
//! the latency and use of the disks behind Docker and the runner workspaces.
//!
//! The wire form, which both the agent and the server read:
//! - `io_pressure`: an object of six integers in hundredths of a percent
//!   (basis points, 0 to 10 000), or absent;
//! - `io_disks`: a list of at most 8 disks, each `{device, await_micros,
//!   util_basis_points}`, with no device named twice, or absent.
//!
//! Both are left out when the agent has nothing to say, so an older agent's
//! sample re-serializes byte for byte. The server refuses a replayed
//! heartbeat whose re-serialized digest differs, so this keeps an older
//! agent's resent heartbeat valid across the server upgrade. Both requests
//! that carry samples (inventory and heartbeat) apply the same checks.
//!
//! The tests build every request from its wire form, so they compile on the
//! types before and after the change.

use anyhow::{Context as _, Result};
use gridops_core::fleet::protocol::inventory::{HeartbeatRequest, InventoryRequest};
use serde_json::{Value, json};

const OBSERVED_AT: &str = "2026-10-09T10:00:05.000Z";
const INCARNATION: &str = "14000000-0000-4000-8000-000000000001";
const SESSION: &str = "13000000-0000-4000-8000-000000000001";

/// A loaded host's pressure: `full avg300` 6.50 %.
fn io_pressure() -> Value {
    json!({
        "some_avg10_basis_points": 1234, "some_avg60_basis_points": 900, "some_avg300_basis_points": 801,
        "full_avg10_basis_points": 700, "full_avg60_basis_points": 680, "full_avg300_basis_points": 650
    })
}

fn disk(device: &str, await_micros: u64, util_basis_points: u64) -> Value {
    json!({"device": device, "await_micros": await_micros, "util_basis_points": util_basis_points})
}

/// The root sample of a newer agent on a loaded host.
fn loaded_sample() -> Value {
    json!({
        "domain_local_key": "root", "observed_at": OBSERVED_AT, "coverage": "partial",
        "cpu_used_millis": 500, "memory_used_mib": 4096, "disk_free_bytes": 1_000_000, "uptime_seconds": 60,
        "io_pressure": io_pressure(),
        "io_disks": [disk("nvme0n1", 13_000, 7_800), disk("sda", 2_000, 3_000)]
    })
}

fn heartbeat(sample: &Value) -> Value {
    json!({
        "request_id": "15000000-0000-4000-8000-000000000001", "host_epoch": 1,
        "control_plane_incarnation": INCARNATION, "authority_session_id": SESSION,
        "boot_id": "boot", "heartbeat_sequence": 1, "observed_at": OBSERVED_AT,
        "samples": [sample]
    })
}

fn inventory(sample: &Value) -> Value {
    json!({
        "request_id": "15000000-0000-4000-8000-000000000002",
        "report": {
            "host_epoch": 1, "control_plane_incarnation": INCARNATION, "authority_session_id": SESSION,
            "boot_id": "boot", "inventory_sequence": 1, "observed_at": OBSERVED_AT,
            "domains": [{
                "local_key": "root", "known_id": null, "parent_local_key": null, "kind": "physical",
                "name": "host", "runtime_identity": null,
                "capacity": {"cpu_millis": 8000, "memory_mib": 16384, "disk_bytes": null}
            }],
            "backends": [], "interactive_sessions": [],
            "samples": [sample]
        }
    })
}

/// Parses `body` as a heartbeat and as an inventory, each carrying `sample`.
/// `Ok` only when both accept it: the check is one per-sample check.
fn both_accept(sample: &Value) -> Result<()> {
    let beat: HeartbeatRequest = serde_json::from_value(heartbeat(sample))
        .with_context(|| format!("the heartbeat refused {sample}"))?;
    assert_eq!(
        serde_json::to_value(beat)?,
        heartbeat(sample),
        "the heartbeat re-serializes as it was sent"
    );
    let report: InventoryRequest = serde_json::from_value(inventory(sample))
        .with_context(|| format!("the inventory refused {sample}"))?;
    assert_eq!(
        serde_json::to_value(report)?,
        inventory(sample),
        "the inventory re-serializes as it was sent"
    );
    Ok(())
}

/// Asserts that both requests refuse `sample` for its values, not for a field
/// they don't know.
fn both_refuse(what: &str, sample: &Value) {
    for (request, error) in [
        (
            "heartbeat",
            serde_json::from_value::<HeartbeatRequest>(heartbeat(sample)).err(),
        ),
        (
            "inventory",
            serde_json::from_value::<InventoryRequest>(inventory(sample)).err(),
        ),
    ] {
        let error = error.map(|error| error.to_string());
        assert!(error.is_some(), "the {request} accepted {what}");
        assert!(
            error
                .as_deref()
                .is_some_and(|error| !error.contains("unknown field")),
            "the {request} refused {what} only for an unknown field: {error:?}"
        );
    }
}

#[test]
fn a_sample_carries_io_pressure_and_disks_and_an_older_agents_sample_reserializes_byte_for_byte()
-> Result<()> {
    // A newer agent's sample round-trips with both fields, in both requests.
    both_accept(&loaded_sample())?;

    // An older agent's heartbeat has neither field. It re-serializes to the
    // same bytes: no `io_pressure: null` or `io_disks: []` is added, so the
    // digest of a resent heartbeat does not change.
    let older = concat!(
        r#"{"request_id":"15000000-0000-4000-8000-000000000001","host_epoch":1,"#,
        r#""control_plane_incarnation":"14000000-0000-4000-8000-000000000001","#,
        r#""authority_session_id":"13000000-0000-4000-8000-000000000001","boot_id":"boot","#,
        r#""heartbeat_sequence":1,"observed_at":"2026-10-09T10:00:05.000Z","samples":[{"#,
        r#""domain_local_key":"root","observed_at":"2026-10-09T10:00:05.000Z","coverage":"partial","#,
        r#""cpu_used_millis":500,"memory_used_mib":4096,"disk_free_bytes":1000000,"uptime_seconds":60}]}"#
    );
    let parsed: HeartbeatRequest = serde_json::from_str(older)?;
    assert_eq!(serde_json::to_string(&parsed)?, older);

    // A newer agent with nothing to say about I/O (no PSI, no disk rates
    // yet) sends the same shape as an older one.
    let mut unknown = loaded_sample();
    let fields = unknown.as_object_mut().context("sample object")?;
    fields.remove("io_pressure");
    fields.remove("io_disks");
    both_accept(&unknown)?;
    Ok(())
}

#[test]
fn io_values_are_basis_points_and_the_disk_list_is_short_and_unique_in_both_requests() -> Result<()>
{
    // The bounds themselves are accepted: 100.00 % and eight disks.
    let mut full = loaded_sample();
    full["io_pressure"]["some_avg10_basis_points"] = json!(10_000);
    full["io_disks"][0]["util_basis_points"] = json!(10_000);
    both_accept(&full)?;
    let mut eight = loaded_sample();
    eight["io_disks"] = (0..8)
        .map(|n| disk(&format!("sd{n}"), 1_000, 100))
        .collect();
    both_accept(&eight)?;

    // Past them, both requests refuse the sample.
    let mut over = loaded_sample();
    over["io_pressure"]["full_avg300_basis_points"] = json!(10_001);
    both_refuse("a pressure over 100 %", &over);
    let mut over = loaded_sample();
    over["io_disks"][1]["util_basis_points"] = json!(10_001);
    both_refuse("a disk busier than 100 %", &over);
    let mut nine = loaded_sample();
    nine["io_disks"] = (0..9)
        .map(|n| disk(&format!("sd{n}"), 1_000, 100))
        .collect();
    both_refuse("nine disks", &nine);
    let mut twice = loaded_sample();
    twice["io_disks"] = json!([disk("sda", 1_000, 100), disk("sda", 2_000, 200)]);
    both_refuse("a disk named twice", &twice);
    let mut negative = loaded_sample();
    negative["io_disks"][0]["await_micros"] = json!(-1);
    both_refuse("a negative await", &negative);
    Ok(())
}
