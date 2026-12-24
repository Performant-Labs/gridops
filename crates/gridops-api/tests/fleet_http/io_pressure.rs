//! #363 (gridops#352): a loaded host shows its I/O pressure, through the real
//! API binary.
//!
//! - A sample's `io_pressure` and `io_disks` are stored and read back as the
//!   host's latest measurement (`/fleet/hosts/{id}`), as its samples
//!   (`/fleet/hosts/{id}/samples`) and as the machine's live stats on the
//!   fleet health page (`/fleet/health`). One read feeds all three (A ruling
//!   4).
//! - An older agent's sample reads as unknown: `ioPressure: null` and
//!   `ioDisks: []` (on the fleet health page, `health_live`'s tests show it).
//! - A resent heartbeat with the new fields gets the same receipt: its
//!   re-serialized digest is stable.
//! - I/O pressure is not admission pressure: `pressure_state` stays what CPU
//!   and memory make it (A finding 6).
//! - The real agent, on a Linux host with PSI, reports the host's I/O pressure
//!   and the disk behind Docker's data root.
//! - #381: against a server that settles on protocol version 1 (every server
//!   from before #363 refuses the I/O fields), the real agent leaves them out
//!   of every sample and keeps its session.

use super::{inventory::*, *};

fn get(f: &Fixture, path: &str) -> reqwest::RequestBuilder {
    f.client.get(f.url(path)).header(header::COOKIE, &f.cookie)
}

/// A loaded host's PSI, as the agent sends it.
fn io_pressure() -> Value {
    json!({
        "some_avg10_basis_points": 1234, "some_avg60_basis_points": 900, "some_avg300_basis_points": 801,
        "full_avg10_basis_points": 700, "full_avg60_basis_points": 680, "full_avg300_basis_points": 650
    })
}

fn io_disks() -> Value {
    json!([
        {"device": "nvme0n1", "await_micros": 13_000, "util_basis_points": 7_800},
        {"device": "sda", "await_micros": 2_000, "util_basis_points": 3_000}
    ])
}

/// The same values as the browser reads them.
fn read_pressure() -> Value {
    json!({
        "someAvg10BasisPoints": 1234, "someAvg60BasisPoints": 900, "someAvg300BasisPoints": 801,
        "fullAvg10BasisPoints": 700, "fullAvg60BasisPoints": 680, "fullAvg300BasisPoints": 650
    })
}

fn read_disks() -> Value {
    json!([
        {"device": "nvme0n1", "awaitMicros": 13_000, "utilBasisPoints": 7_800},
        {"device": "sda", "awaitMicros": 2_000, "utilBasisPoints": 3_000}
    ])
}

async fn pressure_state(f: &Fixture, host: &str) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT pressure_state FROM fleet_hosts WHERE id=?")
            .bind(host)
            .fetch_one(&f.database)
            .await?,
    )
}

/// The fleet health page's live stats of `host`. The API caches the page for
/// 30 s, so a test reads it once, after the samples it checks.
async fn live(f: &Fixture, host: &str) -> Result<Value> {
    let response = get(f, "/health?window=24h").send().await?;
    let status = response.status();
    let health: Value = response.json().await?;
    assert_eq!(status, StatusCode::OK, "{health}");
    health["hosts"]
        .as_array()
        .and_then(|hosts| hosts.iter().find(|item| item["id"] == host))
        .map(|item| item["live"].clone())
        .with_context(|| format!("no machine {host} on the fleet health page: {health}"))
}

#[tokio::test]
async fn a_loaded_hosts_io_pressure_reaches_its_measurement_its_samples_and_fleet_health()
-> Result<()> {
    let f = Fixture::new().await?;
    let (host, secret) = enrolled(&f).await?;
    let incarnation = control_plane(&f).await?;
    let handshake = receipt(
        agent_post(&f, &host, &secret, "handshake")
            .json(&handshake_body())
            .send()
            .await?,
    )
    .await?;
    // The inventory comes from an older agent: no I/O fields.
    receipt(
        agent_post(&f, &host, &secret, "inventory")
            .json(&inventory_body(&handshake, &incarnation))
            .send()
            .await?,
    )
    .await?;
    sqlx::query("UPDATE fleet_hosts SET enrollment_state='approved' WHERE id=?")
        .bind(&host)
        .execute(&f.database)
        .await?;
    let older = receipt(get(&f, &format!("/hosts/{host}")).send().await?).await?;
    let measurement = &older["item"]["latestRootMeasurement"];
    assert_eq!(measurement["ioPressure"], Value::Null, "{measurement}");
    assert_eq!(measurement["ioDisks"], json!([]), "{measurement}");

    // The heartbeat comes from a newer agent on a loaded host.
    let mut beat = heartbeat_body(&handshake, &incarnation);
    beat["samples"] = json!([{
        "domain_local_key": "root", "observed_at": "2026-10-09T10:00:05.000Z", "coverage": "partial",
        "cpu_used_millis": null, "memory_used_mib": 1024, "disk_free_bytes": null, "uptime_seconds": 55,
        "io_pressure": io_pressure(), "io_disks": io_disks()
    }]);
    let accepted = receipt(
        agent_post(&f, &host, &secret, "heartbeat")
            .json(&beat)
            .send()
            .await?,
    )
    .await?;
    assert_eq!(
        accepted,
        receipt(
            agent_post(&f, &host, &secret, "heartbeat")
                .json(&beat)
                .send()
                .await?
        )
        .await?,
        "a resent heartbeat with I/O fields gets the same receipt"
    );

    let detail = receipt(get(&f, &format!("/hosts/{host}")).send().await?).await?;
    let measurement = &detail["item"]["latestRootMeasurement"];
    assert_eq!(measurement["observedAt"], "2026-10-09T10:00:05.000Z");
    assert_eq!(measurement["ioPressure"], read_pressure(), "{measurement}");
    assert_eq!(measurement["ioDisks"], read_disks(), "{measurement}");

    let now = gridops_core::now_millis();
    let window = |millis: i64| {
        chrono::DateTime::from_timestamp_millis(millis)
            .context("test timestamp")
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    };
    let samples = receipt(
        get(
            &f,
            &format!(
                "/hosts/{host}/samples?receivedFrom={}&receivedTo={}",
                window(now - 60_000)?,
                window(now + 1_000)?
            ),
        )
        .send()
        .await?,
    )
    .await?;
    let items = samples["items"].as_array().context("sample items")?;
    let by_time = |at: &str| {
        items
            .iter()
            .find(|item| item["observedAt"] == at)
            .with_context(|| format!("no sample observed at {at}: {samples}"))
    };
    let loaded = by_time("2026-10-09T10:00:05.000Z")?;
    assert_eq!(loaded["ioPressure"], read_pressure(), "{loaded}");
    assert_eq!(loaded["ioDisks"], read_disks(), "{loaded}");
    let unknown = by_time("2026-10-09T10:00:00.000Z")?;
    assert_eq!(unknown["ioPressure"], Value::Null, "{unknown}");
    assert_eq!(unknown["ioDisks"], json!([]), "{unknown}");

    let loaded_live = live(&f, &host).await?;
    assert_eq!(loaded_live["ioPressure"], read_pressure(), "{loaded_live}");
    assert_eq!(loaded_live["ioDisks"], read_disks(), "{loaded_live}");

    // 1 GiB of 16 GiB used and no CPU reading: normal, however loaded the
    // disk.
    assert_eq!(
        pressure_state(&f, &host).await?,
        "normal",
        "I/O pressure does not change admission pressure"
    );
    Ok(())
}

/// The whole disk behind `path`, as `/proc/diskstats` names it: the device
/// of the path's filesystem, or the disk a partition is on. `None` when the
/// filesystem is not on a block device (an overlay, a tmpfs).
#[cfg(target_os = "linux")]
fn backing_disk(path: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    let dev = fs::metadata(path).ok()?.dev();
    let major = ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0000_0fff);
    let minor = ((dev >> 12) & 0xffff_ff00) | (dev & 0x0000_00ff);
    let block = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")).ok()?;
    let disk = if block.join("partition").exists() {
        block.parent()?.to_path_buf()
    } else {
        block
    };
    Some(disk.file_name()?.to_str()?.to_owned())
}

/// The whole disk behind this machine's Docker data root: `data-root` in its
/// `daemon.json` (#374), else the default. `None` as [`backing_disk`]'s, or
/// when the folder isn't there.
#[cfg(target_os = "linux")]
fn docker_disk() -> Option<String> {
    let moved = fs::read("/etc/docker/daemon.json")
        .ok()
        .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
        .and_then(|config| Some(config.get("data-root")?.as_str()?.to_owned()))
        .filter(|path| path.starts_with('/'));
    backing_disk(std::path::Path::new(
        moved.as_deref().unwrap_or("/var/lib/docker"),
    ))
}

/// The real agent, with no measurement injected, on this host. It needs
/// `/proc/pressure/io` (Linux with PSI) for the pressure, and Docker's data
/// root on a block device for the disk; a host without them skips that part.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_agent_reports_the_hosts_io_pressure_and_the_disk_behind_docker() -> Result<()> {
    use gridops_host_agent::{client::Client, journal::Journal, supervisor::Supervisor};
    use tokio::sync::oneshot;

    let psi = fs::read_to_string("/proc/pressure/io").is_ok();
    let docker_disk = docker_disk();
    if !psi && docker_disk.is_none() {
        eprintln!("skipped: no /proc/pressure/io and no Docker data root on a block device");
        return Ok(());
    }
    let f = Fixture::new().await?;
    control_plane(&f).await?;
    let journal = Journal::open(
        &f.directory
            .path()
            .join(format!("agent-{}.sqlite", Uuid::new_v4())),
    )
    .await?;
    let supervisor = Supervisor::new(Client::new(&f.origin)?, journal.clone(), "io-host".into())
        .with_heartbeat(Duration::from_millis(200));
    let code = f.issue("io-pressure-agent").await?;
    supervisor
        .enroll(code["code"].as_str().context("code")?, Some("io-hw"))
        .await?;
    let host = journal
        .identity()
        .await?
        .context("identity")?
        .host_id
        .to_string();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(async move {
        supervisor
            .run(async {
                let _ = stopped.await;
            })
            .await
    });

    let measurement = super::placement::eventually("the agent's I/O readings", || async {
        let detail = receipt(get(&f, &format!("/hosts/{host}")).send().await?).await?;
        let measurement = detail["item"]["latestRootMeasurement"].clone();
        let pressure = !psi || measurement["ioPressure"].is_object();
        let disk = docker_disk.as_ref().is_none_or(|device| {
            measurement["ioDisks"]
                .as_array()
                .is_some_and(|disks| disks.iter().any(|disk| disk["device"] == device.as_str()))
        });
        Ok((pressure && disk).then_some(measurement))
    })
    .await?;
    if psi {
        let pressure = measurement["ioPressure"]
            .as_object()
            .context("I/O pressure")?;
        assert_eq!(pressure.len(), 6, "{measurement}");
        assert!(
            pressure
                .values()
                .all(|value| value.as_u64().is_some_and(|value| value <= 10_000)),
            "{measurement}"
        );
    }
    let disks = measurement["ioDisks"].as_array().context("I/O disks")?;
    let mut names: Vec<_> = disks.iter().map(|disk| disk["device"].clone()).collect();
    names.sort_by_key(ToString::to_string);
    names.dedup();
    assert_eq!(names.len(), disks.len(), "each disk once: {measurement}");
    assert!(
        disks.iter().all(|disk| disk["utilBasisPoints"]
            .as_u64()
            .is_some_and(|util| util <= 10_000)),
        "{measurement}"
    );
    let _ = stop.send(());
    running.await??;
    Ok(())
}

/// #381: the real agent against a server that answers protocol version 1, as
/// every server from before #363 does (they refuse a sample with I/O fields
/// with a 400). The agent leaves the fields out of its inventory and every
/// heartbeat, and its session holds.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_agent_leaves_its_io_readings_out_for_a_server_on_protocol_1() -> Result<()> {
    use gridops_host_agent::{client::Client, journal::Journal, supervisor::Supervisor};
    use tokio::sync::oneshot;

    let psi = fs::read_to_string("/proc/pressure/io").is_ok();
    let docker_disk = docker_disk();
    if !psi && docker_disk.is_none() {
        eprintln!("skipped: the agent would have no I/O readings to leave out");
        return Ok(());
    }
    let f = Fixture::new().await?;
    control_plane(&f).await?;
    sqlx::query("UPDATE fleet_control_plane SET protocol_max=1")
        .execute(&f.database)
        .await?;
    let journal = Journal::open(
        &f.directory
            .path()
            .join(format!("agent-{}.sqlite", Uuid::new_v4())),
    )
    .await?;
    let supervisor = Supervisor::new(Client::new(&f.origin)?, journal.clone(), "v1-host".into())
        .with_heartbeat(Duration::from_millis(200));
    let code = f.issue("protocol-1-agent").await?;
    supervisor
        .enroll(code["code"].as_str().context("code")?, Some("v1-hw"))
        .await?;
    let host = journal
        .identity()
        .await?
        .context("identity")?
        .host_id
        .to_string();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(async move {
        supervisor
            .run(async {
                let _ = stopped.await;
            })
            .await
    });

    // The inventory and at least two heartbeats after it.
    let stored = || async {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_samples WHERE host_id=?")
            .bind(&host)
            .fetch_one(&f.database)
            .await?;
        Ok::<_, anyhow::Error>(count)
    };
    super::placement::eventually("the agent's inventory and heartbeats", || async {
        Ok((stored().await? >= 3).then_some(()))
    })
    .await?;
    assert!(!running.is_finished(), "the agent kept its session");
    let detail = receipt(get(&f, &format!("/hosts/{host}")).send().await?).await?;
    let measurement = &detail["item"]["latestRootMeasurement"];
    assert_eq!(measurement["ioPressure"], Value::Null, "{measurement}");
    assert_eq!(measurement["ioDisks"], json!([]), "{measurement}");
    let with_io: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM host_samples
          WHERE host_id=? AND (io_some_avg10_basis_points IS NOT NULL OR io_disks_json IS NOT NULL)",
    )
    .bind(&host)
    .fetch_one(&f.database)
    .await?;
    assert_eq!(with_io, 0, "no sample carried an I/O field");
    let _ = stop.send(());
    running.await??;
    Ok(())
}
