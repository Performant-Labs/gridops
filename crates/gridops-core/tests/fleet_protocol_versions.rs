//! #381: a newer agent never breaks against an older API. A sample field an
//! older server refuses goes out only on a session that negotiated the
//! version that added it, and the server settles on the highest version both
//! sides speak.

use std::collections::BTreeSet;

use anyhow::{Context as _, Result};
use gridops_core::fleet::{
    capabilities::BackendCapabilities,
    protocol::inventory::{
        ObservedSample, PROTOCOL_CURRENT, PROTOCOL_IO_SAMPLES, PROTOCOL_V1, ProtocolRange,
    },
};
use serde_json::{Value, json};
use sqlx::{
    Row as _,
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// A sample with every field this build knows, I/O fields included.
fn full_sample() -> Result<ObservedSample> {
    Ok(serde_json::from_value(json!({
        "domain_local_key": "root", "observed_at": "2026-12-14T19:51:36.000Z", "coverage": "partial",
        "cpu_used_millis": 250, "memory_used_mib": 1024, "disk_free_bytes": 4096, "uptime_seconds": 55,
        "io_pressure": {
            "some_avg10_basis_points": 1234, "some_avg60_basis_points": 900, "some_avg300_basis_points": 801,
            "full_avg10_basis_points": 700, "full_avg60_basis_points": 680, "full_avg300_basis_points": 650
        },
        "io_disks": [{"device": "nvme0n1", "await_micros": 13_000, "util_basis_points": 7_800}]
    }))?)
}

fn keys(sample: &ObservedSample) -> Result<BTreeSet<String>> {
    let value = serde_json::to_value(sample)?;
    Ok(value
        .as_object()
        .context("a sample is an object")?
        .keys()
        .cloned()
        .collect())
}

/// The fields a version-1 server accepts in a sample: the production API
/// before #363 parses `ObservedSample` with `deny_unknown_fields` and knows
/// exactly these. A new sample field that isn't dropped below its own version
/// in `ObservedSample::for_protocol` fails here, before it can break a
/// deployed server.
const VERSION_1_FIELDS: [&str; 7] = [
    "domain_local_key",
    "observed_at",
    "coverage",
    "cpu_used_millis",
    "memory_used_mib",
    "disk_free_bytes",
    "uptime_seconds",
];

#[test]
fn a_version_1_sample_carries_only_what_a_version_1_server_accepts() -> Result<()> {
    let sample = full_sample()?.for_protocol(PROTOCOL_V1);
    assert_eq!(
        keys(&sample)?,
        VERSION_1_FIELDS.iter().map(ToString::to_string).collect(),
        "a field added to the sample must be dropped below the version that added it"
    );
    let value = serde_json::to_value(&sample)?;
    assert_eq!(
        value["memory_used_mib"], 1024,
        "the other readings stay: {value}"
    );
    Ok(())
}

#[test]
fn a_version_2_sample_keeps_its_io_fields() -> Result<()> {
    let sample = full_sample()?.for_protocol(PROTOCOL_IO_SAMPLES);
    let value = serde_json::to_value(&sample)?;
    assert_eq!(
        value["io_pressure"]["some_avg10_basis_points"], 1234,
        "{value}"
    );
    assert_eq!(value["io_disks"][0]["device"], "nvme0n1", "{value}");
    assert_eq!(sample, full_sample()?, "nothing is dropped at version 2");
    Ok(())
}

#[test]
fn the_highest_version_both_ranges_include_is_negotiated() -> Result<()> {
    let range = |min, max| ProtocolRange::new(min, max).context("valid range");
    // A new agent with a new server, an old server, and an old agent.
    assert_eq!(range(1, 2)?.highest_common(range(1, 2)?), Some(2));
    assert_eq!(range(1, 2)?.highest_common(range(1, 1)?), Some(1));
    assert_eq!(range(1, 1)?.highest_common(range(1, 2)?), Some(1));
    // Ranges that don't meet, either way round.
    assert_eq!(range(3, 4)?.highest_common(range(1, 2)?), None);
    assert_eq!(range(1, 2)?.highest_common(range(3, 4)?), None);
    assert_eq!(range(2, 5)?.highest_common(range(1, 3)?), Some(3));
    // Version 3 (#394): a backend may declare `in_memory_tmp`.
    assert_eq!((PROTOCOL_IO_SAMPLES, PROTOCOL_CURRENT), (2, 3));
    Ok(())
}

/// #394: a backend says that it can keep a runner's `/tmp` in memory. An agent from before #394
/// leaves that out, which reads as "it can't", and its report is written back as it came: a new
/// server never adds the field to it.
#[test]
fn a_backend_report_says_it_keeps_tmp_in_memory_only_when_it_does() -> Result<()> {
    let older = json!({
        "schema_version": 1, "runtime_kind": "docker", "execution_os": "linux", "architecture": "x64",
        "supported_runners": [], "environments": [], "any_image": true,
        "resources": {"cpu": "hard_limit", "memory": "hard_limit", "disk": "estimate"},
        "interactive": "unsupported", "docker_socket": "unsupported",
    });
    let read = |report: &Value| -> Result<Value> {
        let report = serde_json::from_value::<BackendCapabilities>(report.clone())?;
        Ok(serde_json::to_value(report)?)
    };
    assert_eq!(read(&older)?, older);
    let mut newer = older.clone();
    newer["in_memory_tmp"] = json!(true);
    assert_eq!(read(&newer)?, newer);
    Ok(())
}

async fn control_plane_row(pool: &sqlx::SqlitePool) -> Result<(i64, i64, String, String)> {
    let row = sqlx::query(
        "SELECT protocol_min,protocol_max,incarnation,readiness FROM fleet_control_plane WHERE singleton=1",
    )
    .fetch_one(pool)
    .await?;
    Ok((
        row.get("protocol_min"),
        row.get("protocol_max"),
        row.get("incarnation"),
        row.get("readiness"),
    ))
}

#[tokio::test]
async fn startup_raises_the_control_planes_range_to_this_build_and_never_lowers_it() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(directory.path().join("gridops.sqlite"))
                .create_if_missing(true),
        )
        .await?;
    MIGRATOR.run(&pool).await?;

    // A fresh control plane speaks up to this build.
    gridops_core::fleet::ensure_control_plane(&pool).await?;
    let (min, max, incarnation, _) = control_plane_row(&pool).await?;
    assert_eq!((min, max), (1, i64::from(PROTOCOL_CURRENT)));

    // One an older build created (1 to 1) is raised; its incarnation and
    // readiness stay, so no agent session is invalidated.
    sqlx::query("UPDATE fleet_control_plane SET protocol_max=1,readiness='paused'")
        .execute(&pool)
        .await?;
    gridops_core::fleet::ensure_control_plane(&pool).await?;
    assert_eq!(
        control_plane_row(&pool).await?,
        (
            1,
            i64::from(PROTOCOL_CURRENT),
            incarnation.clone(),
            "paused".to_owned()
        )
    );

    // A range above this build (a newer build ran, then this one was rolled
    // back to) is kept: the handshake caps it at what this build speaks.
    sqlx::query("UPDATE fleet_control_plane SET protocol_max=9")
        .execute(&pool)
        .await?;
    gridops_core::fleet::ensure_control_plane(&pool).await?;
    assert_eq!(control_plane_row(&pool).await?.1, 9);
    pool.close().await;
    Ok(())
}

#[test]
fn every_sample_field_is_placed_in_a_protocol_version() -> Result<()> {
    // No `..`: a field added to `ObservedSample` stops this compiling until
    // it is listed here, set in `full_sample`, and dropped in
    // `ObservedSample::for_protocol` below the version that adds it.
    let ObservedSample {
        domain_local_key: _,
        observed_at: _,
        coverage: _,
        cpu_used_millis: _,
        memory_used_mib: _,
        disk_free_bytes: _,
        uptime_seconds: _,
        // Version 2 (`PROTOCOL_IO_SAMPLES`).
        io_pressure: _,
        io_disks: _,
    } = full_sample()?;
    let value: Value = serde_json::to_value(full_sample()?)?;
    assert_eq!(
        value.as_object().context("object")?.len(),
        VERSION_1_FIELDS.len() + 2,
        "the fixture sets every field: {value}"
    );
    Ok(())
}
