//! #362 (gridops#352): a host's I/O pressure and disk latency, from the
//! agent's heartbeat to the machine view and fleet health, driven through
//! the real API process.
//!
//! The contract (the wire is pinned in `gridops-core/tests/fleet_io_pressure.rs`):
//!
//! - **Machine view and fleet health.** `GET /api/v1/fleet/hosts/{id}`'s
//!   `item.latestRootMeasurement.io` and `GET /api/v1/fleet/health`'s
//!   `hosts[].live.io` carry the newest root sample's I/O, camelCase:
//!   `{"pressure": {"some": {"avg10", "avg60", "avg300"}, "full": {...}} | null,
//!     "disks": [{"device", "awaitMicros", "utilHundredths"}]}`, in the
//!   wire's units (hundredths of a percent, microseconds), disks in the
//!   order the agent sent them. Both are `null` for a sample without `io`,
//!   an older agent's, which the server keeps accepting (server-first).
//! - **The concern.** `io-pressure:<host id>`, a warning about that host,
//!   while the host's I/O pressure has stayed high for 15 minutes: the
//!   unbroken run of its newest samples (by `observed_at`, as `host-offline`
//!   reads them) whose `full avg300` is at least 5.00% (500) began 15
//!   minutes or more before now. Its title or detail names the host and the
//!   busiest disk (highest `util`) of the newest sample; it links to a page
//!   of the app about the host; `since` is when the run began. A newest
//!   sample under 5.00% clears it, and so does a run that a sample under
//!   5.00% broke, or one that began under 15 minutes ago.
//!
//! The 5% and 15 minutes are #352's: the loaded host measured `full avg300`
//! of 6–7% during CI waves. `docs/design/fleet-health.md` records them.
//!
//! The fleet health response is cached for 30 s per window, so a test that
//! reads it twice reads two windows; its live part is computed on each read.

use super::inventory::*;
use super::*;
use gridops_core::fleet::protocol::primitives::WireTimestamp;

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;

/// The loaded host of #352: `full avg300` as given, its `NVMe` disk 79% busy
/// at 13.4 ms await, and an idle second disk.
fn io(full_avg300: u32) -> Value {
    json!({
        "pressure": {
            "some": {"avg10": 2310, "avg60": 1875, "avg300": 1420},
            "full": {"avg10": 812, "avg60": 701, "avg300": full_avg300}
        },
        "disks": [
            {"device": "nvme0n1", "await_micros": 13_400, "util_hundredths": 7900},
            {"device": "sda", "await_micros": null, "util_hundredths": 0}
        ]
    })
}

/// [`io`] as the browser reads it.
fn browser_io(full_avg300: u32) -> Value {
    json!({
        "pressure": {
            "some": {"avg10": 2310, "avg60": 1875, "avg300": 1420},
            "full": {"avg10": 812, "avg60": 701, "avg300": full_avg300}
        },
        "disks": [
            {"device": "nvme0n1", "awaitMicros": 13_400, "utilHundredths": 7900},
            {"device": "sda", "awaitMicros": null, "utilHundredths": 0}
        ]
    })
}

fn wire_time(millis: i64) -> Result<Value> {
    Ok(serde_json::to_value(
        WireTimestamp::from_millis(millis).map_err(|_| anyhow::anyhow!("timestamp {millis}"))?,
    )?)
}

/// An approved machine named `name`, with an observation session, its
/// inventory reported, and nothing sent since.
struct Machine {
    id: String,
    name: String,
    secret: String,
    handshake: Value,
    sequence: u64,
}

impl Machine {
    async fn new(f: &Fixture, incarnation: &str, name: &str) -> Result<Self> {
        // Each machine its own enrollment: `enrolled` reuses one idempotency key.
        let issued = f.issue(&format!("io-pressure-{name}")).await?;
        let response = f.consume(issued["code"].as_str().context("code")?).await?;
        assert_eq!(response.status(), StatusCode::CREATED);
        let enrollment: Value = response.json().await?;
        let id = enrollment["host_id"]
            .as_str()
            .context("host id")?
            .to_owned();
        let secret = enrollment["credential"]
            .as_str()
            .context("credential")?
            .to_owned();
        let handshake = receipt(
            agent_post(f, &id, &secret, "handshake")
                .json(&handshake_body())
                .send()
                .await?,
        )
        .await?;
        receipt(
            agent_post(f, &id, &secret, "inventory")
                .json(&inventory_body(&handshake, incarnation))
                .send()
                .await?,
        )
        .await?;
        sqlx::query("UPDATE fleet_hosts SET name=?,enrollment_state='approved' WHERE id=?")
            .bind(name)
            .bind(&id)
            .execute(&f.database)
            .await?;
        Ok(Self {
            id,
            name: name.to_owned(),
            secret,
            handshake,
            sequence: 0,
        })
    }

    /// Sends one heartbeat whose root sample was observed at `observed_at`,
    /// with `io` when given (none is an older agent's sample), and asserts
    /// the server took it.
    async fn heartbeat(
        &mut self,
        f: &Fixture,
        incarnation: &str,
        observed_at: i64,
        io: Option<Value>,
    ) -> Result<()> {
        self.sequence += 1;
        let mut sample = json!({
            "domain_local_key": "root", "observed_at": wire_time(observed_at)?,
            "coverage": "partial", "cpu_used_millis": 800, "memory_used_mib": 2048,
            "disk_free_bytes": 400_000_000_000_i64, "uptime_seconds": 3600
        });
        if let Some(io) = io {
            sample["io"] = io;
        }
        let response = agent_post(f, &self.id, &self.secret, "heartbeat")
            .json(&json!({
                "request_id": Uuid::new_v4(), "host_epoch": 1,
                "control_plane_incarnation": incarnation,
                "authority_session_id": self.handshake["agent_session_id"],
                "boot_id": self.handshake["boot_id"],
                "heartbeat_sequence": self.sequence,
                "observed_at": wire_time(observed_at)?,
                "samples": [sample]
            }))
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "{}'s heartbeat {} must be accepted: {body}",
            self.name,
            self.sequence
        );
        Ok(())
    }

    /// Heartbeats observed `minutes_ago` (fractions allowed) before `now`,
    /// oldest first, each with `full avg300` as paired.
    async fn history(
        &mut self,
        f: &Fixture,
        incarnation: &str,
        now: i64,
        readings: &[(f64, u32)],
    ) -> Result<Vec<i64>> {
        let mut times = Vec::new();
        for &(minutes_ago, full_avg300) in readings {
            #[allow(clippy::cast_possible_truncation)]
            let at = now - (minutes_ago * MINUTE as f64) as i64;
            self.heartbeat(f, incarnation, at, Some(io(full_avg300)))
                .await?;
            times.push(at);
        }
        Ok(times)
    }
}

async fn read(f: &Fixture, path: &str) -> Result<Value> {
    let response = f
        .client
        .get(f.url(path))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await?;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    Ok(body)
}

fn health_host<'a>(health: &'a Value, id: &str) -> Result<&'a Value> {
    health["hosts"]
        .as_array()
        .context("hosts")?
        .iter()
        .find(|host| host["id"] == id)
        .with_context(|| format!("fleet health lists machine {id}: {health}"))
}

fn io_concerns(health: &Value) -> Result<Vec<&Value>> {
    Ok(health["concerns"]
        .as_array()
        .context("concerns")?
        .iter()
        .filter(|concern| {
            concern["key"]
                .as_str()
                .is_some_and(|key| key.starts_with("io-pressure:"))
        })
        .collect())
}

#[tokio::test]
async fn a_loaded_hosts_io_reaches_the_machine_view_and_fleet_health() -> Result<()> {
    let f = Fixture::new().await?;
    let incarnation = control_plane(&f).await?;
    let now = gridops_core::now_millis();
    let mut loaded = Machine::new(&f, &incarnation, "io-loaded").await?;
    loaded
        .heartbeat(&f, &incarnation, now - 30 * SECOND, Some(io(650)))
        .await?;
    // An agent from before #362 sends no `io`: still accepted, read as null.
    let mut older = Machine::new(&f, &incarnation, "io-older-agent").await?;
    older
        .heartbeat(&f, &incarnation, now - 30 * SECOND, None)
        .await?;

    let host = read(&f, &format!("/hosts/{}", loaded.id)).await?;
    assert_eq!(
        host["item"]["latestRootMeasurement"]["io"],
        browser_io(650),
        "the machine view shows the newest sample's I/O pressure and disks: {host}"
    );
    let host = read(&f, &format!("/hosts/{}", older.id)).await?;
    let measurement = &host["item"]["latestRootMeasurement"];
    assert!(
        measurement.get("io").is_some_and(Value::is_null),
        "an older agent's sample has io: null: {measurement}"
    );

    let health = read(&f, "/health?window=24h").await?;
    assert_eq!(
        health_host(&health, &loaded.id)?["live"]["io"],
        browser_io(650),
        "fleet health shows the loaded machine's I/O now"
    );
    let live = &health_host(&health, &older.id)?["live"];
    assert!(
        live.get("io").is_some_and(Value::is_null),
        "the older agent's machine has io: null in fleet health: {live}"
    );
    Ok(())
}

#[tokio::test]
async fn io_pressure_high_for_15_minutes_raises_a_concern_and_a_calm_sample_clears_it() -> Result<()>
{
    let f = Fixture::new().await?;
    let incarnation = control_plane(&f).await?;
    let now = gridops_core::now_millis();
    let mut saturated = Machine::new(&f, &incarnation, "io-saturated").await?;
    // 16 minutes at or over 5.00%, the 12-minute one exactly at it.
    let times = saturated
        .history(
            &f,
            &incarnation,
            now,
            &[(16.0, 650), (12.0, 500), (8.0, 700), (4.0, 680), (0.5, 650)],
        )
        .await?;

    let health = read(&f, "/health?window=24h").await?;
    let concerns = io_concerns(&health)?;
    let key = format!("io-pressure:{}", saturated.id);
    assert_eq!(
        concerns
            .iter()
            .map(|concern| concern["key"].clone())
            .collect::<Vec<_>>(),
        [json!(key)],
        "one I/O pressure concern, for the saturated machine: {health}"
    );
    let concern = concerns[0];
    assert_eq!(concern["severity"], "warning", "{concern}");
    assert_eq!(
        concern["subject"],
        json!({"kind": "host", "id": saturated.id}),
        "{concern}"
    );
    let words = format!(
        "{} {}",
        concern["title"].as_str().unwrap_or_default(),
        concern["detail"].as_str().unwrap_or_default()
    );
    assert!(
        !concern["title"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .is_empty()
            && !concern["detail"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty(),
        "{concern}"
    );
    assert!(
        words.contains("io-saturated"),
        "the concern names the host: {concern}"
    );
    assert!(
        words.contains("nvme0n1"),
        "the concern names the busiest disk: {concern}"
    );
    assert!(
        concern["link"]
            .as_str()
            .is_some_and(|link| link.starts_with('/') && link.contains(&saturated.id)),
        "the concern links to the machine in the app: {concern}"
    );
    let since = concern["since"].as_i64().context("since")?;
    assert!(
        since >= times[0] && since <= now - 15 * MINUTE,
        "since is when the pressure run began ({}), at least 15 min ago: {concern}",
        times[0]
    );

    // The pressure eases: the newest sample is under 5%, and the concern is
    // gone (read on another window: the first is cached for 30 s).
    let calm_at = gridops_core::now_millis();
    saturated
        .heartbeat(&f, &incarnation, calm_at, Some(io(120)))
        .await?;
    let health = read(&f, "/health?window=7d").await?;
    assert_eq!(
        io_concerns(&health)?,
        Vec::<&Value>::new(),
        "a newest sample under 5% clears the concern"
    );
    assert_eq!(
        health_host(&health, &saturated.id)?["live"]["io"],
        browser_io(120),
        "and fleet health shows the eased pressure"
    );
    Ok(())
}

#[tokio::test]
async fn io_pressure_high_for_under_15_minutes_or_broken_by_a_dip_raises_no_concern() -> Result<()>
{
    let f = Fixture::new().await?;
    let incarnation = control_plane(&f).await?;
    let now = gridops_core::now_millis();
    // High for the last 12 minutes only: under 5% 16 minutes ago.
    let mut short = Machine::new(&f, &incarnation, "io-short").await?;
    short
        .history(
            &f,
            &incarnation,
            now,
            &[(16.0, 120), (12.0, 650), (8.0, 700), (4.0, 680), (0.5, 650)],
        )
        .await?;
    // High for 16 minutes but for one sample 8 minutes ago at 4.99%.
    let mut dip = Machine::new(&f, &incarnation, "io-dip").await?;
    dip.history(
        &f,
        &incarnation,
        now,
        &[(16.0, 650), (12.0, 650), (8.0, 499), (4.0, 680), (0.5, 650)],
    )
    .await?;
    // The control: high for 16 minutes throughout, so an empty list can't
    // pass this test.
    let mut sustained = Machine::new(&f, &incarnation, "io-sustained").await?;
    sustained
        .history(
            &f,
            &incarnation,
            now,
            &[(16.0, 650), (12.0, 650), (8.0, 700), (4.0, 680), (0.5, 650)],
        )
        .await?;

    let health = read(&f, "/health?window=24h").await?;
    assert_eq!(
        io_concerns(&health)?
            .iter()
            .map(|concern| concern["key"].clone())
            .collect::<Vec<_>>(),
        [json!(format!("io-pressure:{}", sustained.id))],
        "only io-sustained ({}) has had its pressure high for 15 minutes; io-short is {} and io-dip is {}: {health}",
        sustained.id,
        short.id,
        dip.id
    );
    Ok(())
}
