//! #339: the start gate counts a machine's own start failures, never the
//! control plane's. A burst of API 503s in a busy hour must not set a healthy
//! machine aside, so a start the agent failed as `control_plane` (its
//! registration material could not be fetched from `GridOps`) does not count,
//! while a failure on the machine still does.

use anyhow::Result;
use gridops_core::{
    connect_database_path,
    fleet::{protocol::outcomes::FailureCode, start_health},
    fleet_health::testdata::{self, SeededFleet, SeededHost},
};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

const MINUTE: i64 = 60_000;

struct Database {
    db: SqlitePool,
    fleet: SeededFleet,
    /// Removed on drop, after everything that uses it.
    directory: tempfile::TempDir,
}

impl Database {
    async fn new() -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-start-gate-cause-")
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

    /// A `placement_failed` event on `host` at `at` with exactly `detail`.
    async fn failure(&self, host: &SeededHost, at: i64, detail: &Value) -> Result<()> {
        sqlx::query(
            "INSERT INTO fleet_events (id,host_id,kind,detail_json,created_at)
             VALUES (?,?,'placement_failed',?,?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&host.id)
        .bind(detail.to_string())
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

/// What the server records when the agent answers a start with `code`
/// (`registry::commands::agent_reported`).
fn agent_reported(code: &str, retryable: bool) -> Value {
    json!({
        "reason": "agent_reported",
        "message": format!("The agent reported that the start command failed ({code})."),
        "command_kind": "start_runner",
        "agent_code": code,
        "retryable": retryable,
    })
}

#[test]
fn control_plane_is_a_failure_code_on_the_wire() -> Result<()> {
    assert_eq!(
        serde_json::to_value(FailureCode::ControlPlane)?,
        json!("control_plane")
    );
    assert_eq!(
        serde_json::from_value::<FailureCode>(json!("control_plane"))?,
        FailureCode::ControlPlane
    );
    Ok(())
}

/// Acceptance 7 for the input #339 changes (an agent-reported start
/// failure): the server's own failure leaves the gate open, and the
/// machine's own failure still closes it.
#[tokio::test]
async fn the_control_planes_failures_never_close_a_machines_start_gate() -> Result<()> {
    let database = Database::new().await?;
    let now = gridops_core::now_millis();
    let machine = database.fleet.hosts[0].clone();
    let other = database.fleet.hosts[1].clone();

    // Server-caused: three, then six, control-plane failures. Open.
    for minutes in 1..=6 {
        database
            .failure(
                &machine,
                now - minutes * MINUTE,
                &agent_reported("control_plane", true),
            )
            .await?;
        assert_eq!(
            database.gate(&machine, now).await?,
            None,
            "{minutes} control-plane failures closed the gate"
        );
    }
    // Machine-caused, the same way recorded: three close it.
    for minutes in 1..=3 {
        database
            .failure(
                &other,
                now - minutes * MINUTE,
                &agent_reported("dependency", false),
            )
            .await?;
    }
    let gate = database.gate(&other, now).await?;
    assert_eq!(gate.map(|gate| gate.failures), Some(3), "{gate:?}");

    // Mixed: control-plane failures don't make up the count of two machine
    // failures, and a third machine failure closes it with three counted.
    database
        .failure(&machine, now - 7 * MINUTE, &agent_reported("runtime", true))
        .await?;
    database
        .failure(
            &machine,
            now - 8 * MINUTE,
            &agent_reported("dependency", true),
        )
        .await?;
    assert_eq!(database.gate(&machine, now).await?, None);
    database
        .failure(&machine, now - 9 * MINUTE, &agent_reported("runtime", true))
        .await?;
    let gate = database.gate(&machine, now).await?;
    assert_eq!(gate.map(|gate| gate.failures), Some(3), "{gate:?}");
    database.close().await
}
