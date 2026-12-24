//! #152: the reconcile pass's retention cleanup prunes old inventory
//! snapshots, keeping `inventorySnapshotRetentionDays` (default 7, clamped
//! to 1..=3650) of them, and never an open session's current snapshot. A
//! failing prune is logged and does not stop the rest of the cleanup.
//!
//! #222: the cleanup prunes the other retained tables (webhook deliveries,
//! audit events, capacity samples, machine samples, reconciler passes, and
//! the three fleet health tables of #197) the same way: in bounded batches, so
//! one pass deletes at most `BATCH_SIZE * MAX_BATCHES` rows of each, and a
//! table whose prune fails is logged and does not stop the other tables'
//! prunes or the pass.
//!
//! #343: of webhook deliveries only `processed` ones are pruned: their
//! payload after `webhookRetentionDays` (default 14), their row after a fixed
//! 90 days. A `received` or `failed` delivery keeps both whatever its age. No
//! payload is cleared until the API's webhook sweep (#342) has run once, as
//! its `lastWebhookSweepAt` setting records.
//!
//! #402: agent log lines, kept a day, go in the same bounded batches, and no
//! pass deletes any of the history of a pool left `deleting`.

use super::*;
use gridops_core::connect_database_path;
use gridops_core::fleet::registry::snapshot_retention::{BATCH_SIZE, MAX_BATCHES};

const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;
const HOST: &str = "snapshot-retention-host";
const SESSION: &str = "snapshot-retention-session";
/// The open session's current inventory, received long ago: always kept.
const CURRENT: i64 = 100;

struct Harness {
    app: Reconciler,
    // Last, so the folder is removed after everything that uses it is dropped.
    _temp: tempfile::TempDir,
}

impl Harness {
    /// A reconciler over a fresh database with one host, its open session,
    /// and that session's current snapshot, received 400 days ago.
    async fn new() -> Result<Self> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-snapshot-retention-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::query(
            "INSERT INTO fleet_hosts (id,name,host_os,architecture,created_at,updated_at)
             VALUES (?,'snapshot-retention','linux','x64',1,1)",
        )
        .bind(HOST)
        .execute(&database)
        .await?;
        sqlx::query(
            "INSERT INTO host_credentials (id,host_id,host_epoch,generation,verifier,created_at)
             VALUES ('snapshot-retention-credential',?,1,1,?,1)",
        )
        .bind(HOST)
        // A sha256 in base64url: 43 characters.
        .bind("V".repeat(43))
        .execute(&database)
        .await?;
        sqlx::query(
            "INSERT INTO fleet_observation_sessions
             (session_id,host_id,host_epoch,boot_id,control_plane_incarnation,negotiated_protocol,
              initial_credential_id,initial_credential_generation,current_credential_id,
              current_credential_generation,initial_request_id,initial_body_digest,state,
              created_at,last_seen_at,lease_expires_at,handshake_received_at,
              handshake_lease_expires_at,handshake_state,current_inventory_sequence)
             VALUES (?,?,1,'boot-1','inc-1',1,'snapshot-retention-credential',1,
                     'snapshot-retention-credential',1,'request-1',?,'observing',1,1,1,1,1,
                     'observing',?)",
        )
        .bind(SESSION)
        .bind(HOST)
        .bind("A".repeat(43))
        .bind(CURRENT)
        .execute(&database)
        .await?;
        let config = Config::from_env()?;
        let app = Reconciler {
            github: GitHubClient::new(config.clone())?,
            config,
            database,
            bitbucket: BitbucketClient::new()?,
            gitlab: Arc::new(gridops_core::gitlab::fake::FakeGitLab::default()),
            vault: Vault::new([0; 32], b"reconciler-test".to_vec()),
            http: reqwest::Client::new(),
            pass: Arc::default(),
            tart: Arc::new(tart_lane::TartLane::new(
                Arc::default(),
                tart_lane::SLOT_WATCH_INTERVAL,
            )),
            sightings: Arc::default(),
            early: Arc::default(),
            demands: Arc::default(),
            kept_places: Arc::default(),
        };
        let harness = Self {
            app,
            _temp: directory_temp,
        };
        harness.snapshot(CURRENT, now_millis() - 400 * DAY).await?;
        Ok(harness)
    }

    async fn finish(self) -> Result<()> {
        self.app.database.close().await;
        Ok(())
    }

    /// Snapshot `sequence` of the open session, received at `received_at`.
    async fn snapshot(&self, sequence: i64, received_at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO fleet_inventory_snapshots
             (host_id,authority_session_id,host_epoch,control_plane_incarnation,inventory_sequence,
              digest,snapshot_json,received_at,receipt_lease_expires_at,receipt_state,
              inventory_revision,domain_mappings_json,backend_mappings_json,interactive_mappings_json)
             VALUES (?,?,1,'inc-1',?,?,'{}',?,?,'reconciling',1,'[]','[]','[]')",
        )
        .bind(HOST)
        .bind(SESSION)
        .bind(sequence)
        .bind("A".repeat(43))
        .bind(received_at)
        .bind(received_at + 60_000)
        .execute(&self.app.database)
        .await?;
        Ok(())
    }

    /// Stores the retention setting as the settings API does (a JSON number).
    async fn retain_days(&self, days: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO settings (key,value,updated_at) VALUES ('inventorySnapshotRetentionDays',?,1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        )
        .bind(days.to_string())
        .execute(&self.app.database)
        .await?;
        Ok(())
    }

    /// The sequences of the snapshots left, in order.
    async fn remaining(&self) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT inventory_sequence FROM fleet_inventory_snapshots ORDER BY inventory_sequence",
        )
        .fetch_all(&self.app.database)
        .await?)
    }

    /// The parents capacity samples need: an installation and a runner pool.
    async fn capacity_parents(&self) -> Result<()> {
        sqlx::raw_sql(
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,
                                        repository_selection,created_at,updated_at)
               VALUES (1,1,'retention-org','Organization','Organization','selected',1,1);
             INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,created_at,updated_at)
               VALUES ('retention-pool',1,'retention','organization','[]','runner:latest',1,1);",
        )
        .execute(&self.app.database)
        .await?;
        Ok(())
    }

    /// Inserts `count` rows of `table` in one statement, the first stamped
    /// `youngest` and each next one `table.step` older, so insertion (rowid)
    /// order is the reverse of age.
    async fn rows(&self, table: Table, count: i64, youngest: i64) -> Result<()> {
        let Table {
            name,
            columns,
            values,
            step,
            ..
        } = table;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO {name} ({columns})
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?),
               s(at) AS (SELECT ? - (i - 1) * ? FROM n)
             SELECT {values} FROM s"
        )))
        .bind(count)
        .bind(youngest)
        .bind(step)
        .execute(&self.app.database)
        .await?;
        Ok(())
    }

    /// The retention-column values left in `table`, oldest first.
    async fn stamps(&self, table: Table) -> Result<Vec<i64>> {
        let Table { name, column, .. } = table;
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {column} FROM {name} ORDER BY {column}"
        )))
        .fetch_all(&self.app.database)
        .await?)
    }

    /// Stores an integer setting as the settings API does (a JSON number).
    async fn setting(&self, key: &str, value: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO settings (key,value,updated_at) VALUES (?,?,1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        )
        .bind(key)
        .bind(value.to_string())
        .execute(&self.app.database)
        .await?;
        Ok(())
    }
}

/// A table the cleanup prunes in batches (#222): its name, the column its
/// retention cutoff applies to, its window in days when no setting is stored,
/// and how the tests insert rows into it (the columns, and their values over
/// `s(at)`, `at` being the retention column's value), each row `step`
/// milliseconds older than the one before. The two hourly fleet health tables
/// step by an hour: their `hour` must be a whole hour, and is in their
/// primary key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Table {
    name: &'static str,
    column: &'static str,
    default_days: i64,
    columns: &'static str,
    values: &'static str,
    step: i64,
}

/// Processed deliveries: the only ones whose rows are deleted (#343).
const WEBHOOKS: Table = Table {
    name: "webhook_deliveries",
    column: "received_at",
    default_days: 90,
    columns: "id,event,signature_valid,status,payload,received_at",
    values: "lower(hex(randomblob(16))),'push',1,'processed','{}',at",
    step: 1,
};
const AUDIT: Table = Table {
    name: "audit_events",
    column: "created_at",
    default_days: 365,
    columns: "id,actor_label,action,target_type,created_at",
    values: "lower(hex(randomblob(16))),'retention-test','test','test',at",
    step: 1,
};
const CAPACITY: Table = Table {
    name: "capacity_samples",
    column: "recorded_at",
    default_days: 31,
    columns: "id,installation_id,pool_id,recorded_at",
    values: "lower(hex(randomblob(16))),1,'retention-pool',at",
    step: 1,
};
const MACHINES: Table = Table {
    name: "host_samples",
    column: "received_at",
    default_days: 31,
    columns: "host_id,host_epoch,observed_at,received_at,coverage",
    values: "'snapshot-retention-host',1,1,at,'unknown'",
    step: 1,
};
const PASSES: Table = Table {
    name: "reconciler_passes",
    column: "started_at",
    default_days: 31,
    columns: "started_at,duration_ms",
    values: "at,1",
    step: 1,
};
const HEALTH_HOURLY: Table = Table {
    name: "fleet_health_hourly",
    column: "hour",
    default_days: 90,
    columns: "hour,host_id,pool_id,category,job_count,completed_count,infra_failure_count,\
              duration_ms_sum,cpu_seconds_sum,queue_wait_histogram,duration_histogram,computed_at",
    values: "at,'unmanaged','unmanaged','other',1,1,0,10,0.5,\
             '[0,0,0,0,0,0,0,0,0]','[0,0,0,0,0,0,0,0,0]',at",
    step: HOUR,
};
const HOST_HOURLY: Table = Table {
    name: "fleet_host_hourly",
    column: "hour",
    default_days: 90,
    columns: "hour,host_id,online_minutes,start_attempts,start_failures_json,\
              uncertain_placements,computed_at",
    values: "at,'snapshot-retention-host',0,0,'{}',0,at",
    step: HOUR,
};
const HEALTH_SNAPSHOTS: Table = Table {
    name: "fleet_health_snapshots",
    column: "recorded_at",
    default_days: 90,
    columns: "recorded_at,\"window\",fleet_score,host_scores_json",
    values: "at,'24h',NULL,'{}'",
    step: 1,
};

/// How the tests fill each table the cleanup prunes in batches. An
/// exhaustive `match`, so a new `RetentionTable` does not compile until it
/// has test rows, and so the cap and isolation tests cover it.
const fn table(retained: RetentionTable) -> Table {
    match retained {
        RetentionTable::WebhookDeliveries => WEBHOOKS,
        RetentionTable::AuditEvents => AUDIT,
        RetentionTable::CapacitySamples => CAPACITY,
        RetentionTable::HostSamples => MACHINES,
        RetentionTable::ReconcilerPasses => PASSES,
        RetentionTable::FleetHealthHourly => HEALTH_HOURLY,
        RetentionTable::FleetHostHourly => HOST_HOURLY,
        RetentionTable::FleetHealthSnapshots => HEALTH_SNAPSHOTS,
    }
}

/// Every table the cleanup prunes in batches, besides the snapshots: one per
/// entry of `RetentionTable::ALL`, which `tests/retention.rs` pins to name
/// all eight retained tables once.
fn tables() -> Vec<Table> {
    RetentionTable::ALL.into_iter().map(table).collect()
}

/// `millis` rounded down to a whole hour, which every table accepts.
const fn whole_hour(millis: i64) -> i64 {
    millis - millis.rem_euclid(HOUR)
}

#[tokio::test]
async fn retention_keeps_the_configured_days_of_snapshots_seven_by_default() -> Result<()> {
    let h = Harness::new().await?;
    let now = now_millis();

    // No setting: seven days are kept.
    h.snapshot(1, now - 7 * DAY - HOUR).await?;
    h.snapshot(2, now - 7 * DAY + HOUR).await?;
    cleanup_retention(&h.app).await?;
    assert_eq!(h.remaining().await?, [2, CURRENT], "the default is 7 days");

    // Thirty days.
    h.retain_days(30).await?;
    h.snapshot(3, now - 8 * DAY).await?;
    h.snapshot(4, now - 31 * DAY).await?;
    cleanup_retention(&h.app).await?;
    assert_eq!(h.remaining().await?, [2, 3, CURRENT], "30 days are kept");

    // Below the range: one day, not zero (zero would take snapshot 6 too).
    h.retain_days(0).await?;
    h.snapshot(5, now - DAY - HOUR).await?;
    h.snapshot(6, now - DAY + HOUR).await?;
    cleanup_retention(&h.app).await?;
    assert_eq!(h.remaining().await?, [6, CURRENT], "0 days is clamped to 1");

    // Above the range: 3,650 days, not 5,000.
    h.retain_days(5_000).await?;
    h.snapshot(7, now - 3_651 * DAY).await?;
    h.snapshot(8, now - 3_649 * DAY).await?;
    cleanup_retention(&h.app).await?;
    assert_eq!(
        h.remaining().await?,
        [6, 8, CURRENT],
        "5,000 days is clamped to 3,650"
    );
    h.finish().await
}

/// A prune that fails is logged, and the pass's other retention deletes
/// still run. (Guard: holds before the prune exists too.)
#[tokio::test]
async fn a_failing_snapshot_prune_does_not_stop_the_rest_of_the_cleanup() -> Result<()> {
    let h = Harness::new().await?;
    let now = now_millis();
    h.snapshot(1, now - 30 * DAY).await?;
    sqlx::raw_sql(
        "CREATE TRIGGER snapshot_retention_test_refuses_deletes
         BEFORE DELETE ON fleet_inventory_snapshots
         BEGIN SELECT RAISE(ABORT,'snapshot deletes refused by the test'); END;",
    )
    .execute(&h.app.database)
    .await?;
    sqlx::query("INSERT INTO reconciler_passes (started_at,duration_ms) VALUES (?,1)")
        .bind(now - 40 * DAY)
        .execute(&h.app.database)
        .await?;

    cleanup_retention(&h.app).await?;

    let passes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reconciler_passes")
        .fetch_one(&h.app.database)
        .await?;
    assert_eq!(passes, 0, "the reconciler-pass retention still ran");
    assert_eq!(h.remaining().await?, [1, CURRENT]);
    h.finish().await
}

/// Each table keeps its own window: processed webhook deliveries 90 days
/// (fixed since #343; `webhookRetentionDays` now governs their payloads, see
/// below), audit events `auditRetentionDays` (default 365), and capacity
/// samples, machine samples and reconciler passes 31 days. (Guard: holds before #222 too; the batching must not move a
/// cutoff.) The fleet health tables' 90 days are guarded in one place,
/// `fleet_health_wiring_tests::retention_keeps_90_days_of_fleet_health_rows`.
#[tokio::test]
async fn each_retained_table_keeps_its_own_window() -> Result<()> {
    const WINDOWED: [Table; 5] = [WEBHOOKS, AUDIT, CAPACITY, MACHINES, PASSES];
    let h = Harness::new().await?;
    h.capacity_parents().await?;
    let now = now_millis();
    for table in WINDOWED {
        h.rows(table, 1, now - table.default_days * DAY - HOUR)
            .await?;
        h.rows(table, 1, now - table.default_days * DAY + HOUR)
            .await?;
    }
    cleanup_retention(&h.app).await?;
    for table in WINDOWED {
        assert_eq!(
            h.stamps(table).await?,
            [now - table.default_days * DAY + HOUR],
            "{} keeps {} days by default",
            table.name,
            table.default_days
        );
    }

    // The configurable window follows its setting; `webhookRetentionDays`
    // no longer moves the webhook rows' 90 days.
    h.setting("webhookRetentionDays", 10).await?;
    h.setting("auditRetentionDays", 20).await?;
    h.rows(AUDIT, 1, now - 20 * DAY + HOUR).await?;
    cleanup_retention(&h.app).await?;
    assert_eq!(
        h.stamps(WEBHOOKS).await?,
        [now - 90 * DAY + HOUR],
        "processed webhook rows keep 90 days whatever webhookRetentionDays says"
    );
    assert_eq!(
        h.stamps(AUDIT).await?,
        [now - 20 * DAY + HOUR],
        "auditRetentionDays 20"
    );
    h.finish().await
}

/// The incident (#222): one pass must not delete everything old in one write
/// lock. After a long gap a pass deletes at most `BATCH_SIZE * MAX_BATCHES`
/// rows of each table, oldest first; the rest goes on the next pass.
#[tokio::test]
async fn a_pass_deletes_at_most_batch_size_times_max_batches_rows_of_each_table() -> Result<()> {
    let h = Harness::new().await?;
    h.capacity_parents().await?;
    let cap = BATCH_SIZE * i64::from(MAX_BATCHES);
    let youngest = whole_hour(now_millis() - 400 * DAY);
    for table in tables() {
        h.rows(table, cap + 1, youngest).await?;
    }

    cleanup_retention(&h.app).await?;

    for table in tables() {
        assert_eq!(
            h.stamps(table).await?,
            [youngest],
            "{}: one pass deletes the {cap} oldest of {} old rows, no more",
            table.name,
            cap + 1
        );
    }
    h.finish().await
}

/// A table whose prune fails is logged, and the other tables are still
/// pruned and the cleanup (so the reconcile pass) still succeeds. Each table
/// in turn refuses its deletes through a test-only trigger.
#[tokio::test]
async fn a_failing_table_prune_does_not_stop_the_other_tables_or_the_pass() -> Result<()> {
    for refused in tables() {
        let h = Harness::new().await?;
        h.capacity_parents().await?;
        let old = whole_hour(now_millis() - 400 * DAY);
        for table in tables() {
            h.rows(table, 1, old).await?;
        }
        h.snapshot(1, old).await?;
        let name = refused.name;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER retention_test_refuses_deletes BEFORE DELETE ON {name}
             BEGIN SELECT RAISE(ABORT,'{name} deletes refused by the test'); END;"
        )))
        .execute(&h.app.database)
        .await?;

        let result = cleanup_retention(&h.app).await;

        let mut left = Vec::new();
        for table in tables() {
            left.push((table.name, h.stamps(table).await?.len()));
        }
        let expected: Vec<_> = tables()
            .iter()
            .map(|table| (table.name, usize::from(*table == refused)))
            .collect();
        assert!(
            result.is_ok() && left == expected,
            "with {name} refusing deletes: cleanup returned {result:?}, rows left {left:?}"
        );
        assert_eq!(
            h.remaining().await?,
            [CURRENT],
            "with {name} refusing deletes, the snapshot prune still ran"
        );
        h.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// #343: webhook deliveries
// ---------------------------------------------------------------------------

impl Harness {
    /// Inserts a webhook delivery `id` in `status`, received at `at`, with a
    /// payload.
    async fn delivery(&self, id: &str, status: &str, at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO webhook_deliveries (id,event,signature_valid,status,payload,received_at)
             VALUES (?,'workflow_job',1,?,'{\"zen\":\"kept\"}',?)",
        )
        .bind(id)
        .bind(status)
        .bind(at)
        .execute(&self.app.database)
        .await?;
        Ok(())
    }

    /// Every delivery left, by id, and whether it still has its payload.
    async fn deliveries(&self) -> Result<Vec<(String, bool)>> {
        Ok(
            sqlx::query_as("SELECT id,payload IS NOT NULL FROM webhook_deliveries ORDER BY id")
                .fetch_all(&self.app.database)
                .await?,
        )
    }

    /// Records that the API's webhook sweep has run, as the sweep does after
    /// each pass (A ruling 7).
    async fn sweep_has_run(&self) -> Result<()> {
        sqlx::query(
            "INSERT INTO settings (key,value,updated_at) VALUES ('lastWebhookSweepAt',?,1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        )
        .bind(now_millis().to_string())
        .execute(&self.app.database)
        .await?;
        Ok(())
    }
}

fn kept(id: &str, payload: bool) -> (String, bool) {
    (id.to_owned(), payload)
}

/// The approved rule (#343): a processed delivery's payload is cleared once
/// it is older than `webhookRetentionDays` (14 when unset, a stored value
/// respected) and its row is deleted after 90 days. A delivery in `received`
/// or `failed` keeps its row and its payload however old it is.
#[tokio::test]
async fn only_processed_webhook_payloads_are_cleared_after_the_setting_and_their_rows_after_90_days()
-> Result<()> {
    let h = Harness::new().await?;
    h.sweep_has_run().await?;
    let now = now_millis();
    for status in ["failed", "processed", "received"] {
        for days in [13, 15, 91] {
            h.delivery(&format!("{status}-{days:02}"), status, now - days * DAY)
                .await?;
        }
    }

    cleanup_retention(&h.app).await?;

    assert_eq!(
        h.deliveries().await?,
        [
            kept("failed-13", true),
            kept("failed-15", true),
            kept("failed-91", true),
            kept("processed-13", true),
            kept("processed-15", false),
            kept("received-13", true),
            kept("received-15", true),
            kept("received-91", true),
        ],
        "14 days by default: processed-15 loses its payload, processed-91 its row"
    );

    // A stored value is respected.
    h.setting("webhookRetentionDays", 30).await?;
    h.delivery("processed-29", "processed", now - 29 * DAY)
        .await?;
    h.delivery("processed-31", "processed", now - 31 * DAY)
        .await?;
    cleanup_retention(&h.app).await?;
    let left = h.deliveries().await?;
    assert!(
        left.contains(&kept("processed-29", true)) && left.contains(&kept("processed-31", false)),
        "webhookRetentionDays 30: {left:?}"
    );
    h.finish().await
}

/// No payload is cleared until the webhook sweep has had its first pass on
/// this version (brief req 11, A ruling 7), so the deliveries left
/// unprocessed before the deploy are handled first.
#[tokio::test]
async fn no_webhook_payload_is_cleared_before_the_sweep_has_run() -> Result<()> {
    let h = Harness::new().await?;
    let now = now_millis();
    h.delivery("processed-20", "processed", now - 20 * DAY)
        .await?;

    cleanup_retention(&h.app).await?;
    assert_eq!(
        h.deliveries().await?,
        [kept("processed-20", true)],
        "before the sweep has run"
    );

    h.sweep_has_run().await?;
    cleanup_retention(&h.app).await?;
    assert_eq!(
        h.deliveries().await?,
        [kept("processed-20", false)],
        "once the sweep has run"
    );
    h.finish().await
}

/// The payload clear is bounded like the row prunes (#222): after a long gap
/// one pass clears at most `BATCH_SIZE * MAX_BATCHES` payloads, oldest first,
/// and the rest goes on the next pass.
#[tokio::test]
async fn a_pass_clears_at_most_batch_size_times_max_batches_webhook_payloads() -> Result<()> {
    let h = Harness::new().await?;
    h.sweep_has_run().await?;
    let cap = BATCH_SIZE * i64::from(MAX_BATCHES);
    let youngest = now_millis() - 30 * DAY;
    sqlx::query(
        "INSERT INTO webhook_deliveries (id,event,signature_valid,status,payload,received_at)
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?)
         SELECT 'bulk-' || i,'workflow_job',1,'processed','{}',? - (i - 1) FROM n",
    )
    .bind(cap + 1)
    .bind(youngest)
    .execute(&h.app.database)
    .await?;

    cleanup_retention(&h.app).await?;

    let with_payload: Vec<i64> = sqlx::query_scalar(
        "SELECT received_at FROM webhook_deliveries WHERE payload IS NOT NULL
         ORDER BY received_at DESC",
    )
    .fetch_all(&h.app.database)
    .await?;
    assert_eq!(
        (with_payload.len(), with_payload.first()),
        (1, Some(&youngest)),
        "one pass clears the {cap} oldest of {} old payloads, no more",
        cap + 1
    );
    h.finish().await
}

/// A payload clear that fails is logged, and the pass's other retention
/// deletes still run and the cleanup still succeeds, as for the row prunes.
/// (Guard: holds before #343 too.)
#[tokio::test]
async fn a_failing_webhook_payload_clear_does_not_stop_the_rest_of_the_cleanup() -> Result<()> {
    let h = Harness::new().await?;
    h.sweep_has_run().await?;
    let now = now_millis();
    h.delivery("processed-20", "processed", now - 20 * DAY)
        .await?;
    sqlx::raw_sql(
        "CREATE TRIGGER webhook_payload_test_refuses_updates
         BEFORE UPDATE ON webhook_deliveries
         BEGIN SELECT RAISE(ABORT,'webhook updates refused by the test'); END;",
    )
    .execute(&h.app.database)
    .await?;
    h.rows(PASSES, 1, now - 40 * DAY).await?;

    let result = cleanup_retention(&h.app).await;

    assert!(result.is_ok(), "cleanup returned {result:?}");
    assert_eq!(
        h.stamps(PASSES).await?,
        [0_i64; 0],
        "the reconciler-pass retention still ran"
    );
    assert_eq!(h.deliveries().await?, [kept("processed-20", true)]);
    h.finish().await
}

/// One pass deletes the agent log lines older than a day in transactions of
/// at most `BATCH_SIZE` rows, so a machine's backlog never holds the write
/// lock for one long delete (#402). It leaves a pool that is `deleting` and
/// its history alone: deleting that takes a request.
#[tokio::test]
async fn a_pass_prunes_agent_logs_in_batches_and_deletes_no_pool() -> Result<()> {
    let setup = start_tests::Setup::new(
        "INSERT INTO runner_pools (id,installation_id,name,scope,image,paused,state,created_at,updated_at)
           VALUES ('pool-deleting',1,'deleting','organization','runner:latest',1,'deleting',3,3);
         INSERT INTO runner_events (id,pool_id,event,message,created_at)
           VALUES ('pool-deleting-event','pool-deleting','Pool scaled','fixture',1);
         INSERT INTO fleet_hosts (id,name,host_os,architecture,created_at,updated_at)
           VALUES ('snapshot-retention-host','snapshot-retention','linux','x64',1,1);",
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await?;
    let database = &setup.app.database;
    let old = BATCH_SIZE * 3 + 1;
    let now = now_millis();
    for (lines, received_at) in [(old, now - 25 * HOUR), (2, now - 23 * HOUR)] {
        sqlx::query(
            "INSERT INTO fleet_agent_logs (host_id,logged_at,level,target,message,received_at)
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
             SELECT ?2,?3,'info','test','line',?3 FROM n",
        )
        .bind(lines)
        .bind(HOST)
        .bind(received_at)
        .execute(database)
        .await?;
    }
    // The log lines each transaction deletes, through any connection.
    let deleted = Arc::new(std::sync::Mutex::new(Vec::<i64>::new()));
    let mut connections = Vec::new();
    for _ in 0..database.options().get_max_connections() {
        connections.push(database.acquire().await?);
    }
    for connection in &mut connections {
        let open = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let deleting = Arc::clone(&open);
        let deleted = Arc::clone(&deleted);
        let mut handle = connection.lock_handle().await?;
        handle.set_update_hook(move |change| {
            if change.operation == sqlx::sqlite::SqliteOperation::Delete
                && change.table == "fleet_agent_logs"
            {
                deleting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        handle.set_commit_hook(move || {
            let lines = open.swap(0, std::sync::atomic::Ordering::SeqCst);
            if lines > 0 {
                deleted
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(lines);
            }
            true
        });
    }
    drop(connections);

    tokio::time::timeout(start_tests::PASS_LIMIT, reconcile(&setup.app)).await??;

    let deleted = deleted
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(deleted.iter().sum::<i64>(), old, "every old line went");
    assert!(
        deleted.iter().all(|lines| *lines <= BATCH_SIZE),
        "log lines deleted by each transaction, {BATCH_SIZE} at most: {deleted:?}"
    );
    let left: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM fleet_agent_logs),
                (SELECT COUNT(*) FROM runner_pools WHERE id='pool-deleting' AND state='deleting' AND paused=1),
                (SELECT COUNT(*) FROM runner_events WHERE id='pool-deleting-event')",
    )
    .fetch_one(database)
    .await?;
    assert_eq!(
        left,
        (2, 1, 1),
        "today's log lines, the pool left deleting, and its history"
    );
    setup.finish().await
}
