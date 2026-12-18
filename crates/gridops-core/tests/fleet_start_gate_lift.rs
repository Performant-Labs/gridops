//! #397: an operator can lift a machine's start gate early. The lift is a
//! reset, like a successful start: `start_health::start_gate` counts only the
//! failures after the latest of the two, so a lift after the failures opens
//! the gate at once, and three new failures after it close it again.
//!
//! The rule lives in `start_gate`, which every reader of the gate calls (the
//! host read, the Overview alert, fleet health's live concern, admission and,
//! through the host read, release pre-flight). The lift is recorded as a
//! `fleet_events` row of kind `fleet.host.start_gate_lifted`, written by the
//! registry's `audit_and_event`; this test writes that row directly so it pins
//! the rule alone.

use anyhow::{Context as _, Result};
use gridops_core::{
    connect_database_path,
    fleet::start_health,
    fleet_health::testdata::{self, SeededFleet, SeededHost},
};
use serde_json::json;
use sqlx::SqlitePool;
use uuid::Uuid;

const MINUTE: i64 = 60_000;

/// The kind a lift is stored as: `audit_and_event` writes its action as the
/// event's kind (brief, "Implementation notes").
const LIFTED: &str = "fleet.host.start_gate_lifted";

struct Database {
    db: SqlitePool,
    fleet: SeededFleet,
    /// Removed on drop, after everything that uses it.
    directory: tempfile::TempDir,
}

impl Database {
    async fn new() -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-start-gate-lift-")
            .tempdir()?;
        let db = connect_database_path(&directory.path().join("db.sqlite")).await?;
        let fleet = testdata::seed_fleet(&db).await?;
        Ok(Self {
            db,
            fleet,
            directory,
        })
    }

    async fn gate(&self, host: &SeededHost, now: i64) -> Result<Option<start_health::StartGate>> {
        let mut tx = self.db.begin().await?;
        let gate = start_health::start_gate(&mut tx, &host.id, now).await?;
        tx.rollback().await?;
        Ok(gate)
    }

    /// A start on `host` that timed out at `at`: a failure the gate counts.
    async fn failure(&self, host: &SeededHost, at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO fleet_events (id,host_id,kind,detail_json,created_at)
             VALUES (?,?,'placement_failed',?,?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&host.id)
        .bind(json!({"reason": "start_deadline_expired", "message": "Timed out."}).to_string())
        .bind(at)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    /// An operator's lift of `host`'s gate at `at`, as `audit_and_event`
    /// records it (no token, so no `viaApiToken` in the detail).
    async fn lift(&self, host: &SeededHost, at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO fleet_events (id,host_id,actor_user_id,kind,detail_json,created_at)
             VALUES (?,?,NULL,?,'{}',?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&host.id)
        .bind(LIFTED)
        .bind(at)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    async fn close(self) -> Result<()> {
        self.db.close().await;
        self.directory.close()?;
        Ok(())
    }
}

/// Brief, Tests: "a lift after the failures clears the gate, and three
/// failures after the lift set it again". Only failures after the lift count,
/// and only the machine that was lifted opens.
#[tokio::test]
async fn a_lift_after_the_failures_opens_the_gate_and_three_failures_after_it_close_it_again()
-> Result<()> {
    let database = Database::new().await?;
    let now = gridops_core::now_millis();
    let machine = database.fleet.hosts[0].clone();
    let other = database.fleet.hosts[1].clone();
    for minutes in [9, 8, 7] {
        database.failure(&machine, now - minutes * MINUTE).await?;
        database.failure(&other, now - minutes * MINUTE).await?;
    }
    let gate = database.gate(&machine, now).await?;
    assert_eq!(gate.map(|gate| gate.failures), Some(3), "{gate:?}");

    // The operator fixed the cause and lifts the gate: it opens at once,
    // although all three failures are still inside the 15-minute window.
    database.lift(&machine, now - 6 * MINUTE).await?;
    assert_eq!(
        database.gate(&machine, now).await?,
        None,
        "a lift after the failures did not open the gate"
    );
    // A lift is for one machine: the other one stays set aside.
    let gate = database.gate(&other, now).await?;
    assert_eq!(
        gate.map(|gate| gate.failures),
        Some(3),
        "another machine's lift opened this one: {gate:?}"
    );

    // The protection stays: two failures after the lift are not enough...
    database.failure(&machine, now - 5 * MINUTE).await?;
    database.failure(&machine, now - 4 * MINUTE).await?;
    assert_eq!(database.gate(&machine, now).await?, None);
    // ...and a third sets the machine aside again, counting only the
    // failures after the lift (not the three before it).
    database.failure(&machine, now - 3 * MINUTE).await?;
    let gate = database
        .gate(&machine, now)
        .await?
        .context("three failures after the lift did not set the machine aside")?;
    assert_eq!(gate.failures, 3, "{gate:?}");
    assert_eq!(gate.since, now - 5 * MINUTE, "{gate:?}");
    assert_eq!(
        gate.until,
        now - 5 * MINUTE + start_health::START_GATE_WINDOW_MILLIS,
        "{gate:?}"
    );
    database.close().await
}
