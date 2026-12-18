//! #397: fleet health's `start-gate:<host>` warning after an operator lifts
//! the gate. The warning is computed live from `start_health::start_gate`,
//! but `GET /api/v1/fleet/health` caches its whole answer for up to 30 s
//! (`CACHE_TTL_MILLIS`), and the lift adds no hook into that cache (option (a),
//! chosen by the operator on 2026-12-18). So the warning is gone on the next
//! computation: here, once the health clock has moved past the cache.
//!
//! The real routers and the database source, with only the health clock
//! replaced (`Harness::with_database_source`). Mounted from `fleet/mod.rs`.

use anyhow::Result;
use axum::http::{Method, StatusCode};
use gridops_core::{fleet::failure::PlacementFailureReason, fleet_health::testdata};
use serde_json::Value;

use super::health_test_support::{HEALTH, Harness};

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;

/// The keys of the answer's start-gate concerns.
fn start_gate_concerns(body: &Value) -> Vec<String> {
    body["concerns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|concern| concern["key"].as_str())
        .filter(|key| key.starts_with("start-gate:"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn the_health_warning_is_gone_when_health_is_next_computed_after_a_lift() -> Result<()> {
    let harness = Harness::with_database_source().await?;
    let fleet = testdata::seed_fleet(&harness.database).await?;
    let host = fleet.host("host-e")?.clone();
    // The health clock reads the wall clock's time, as the registry that
    // records the lift does.
    let now = gridops_core::now_millis();
    harness.clock.set(now);
    for minutes in [3, 6, 9] {
        testdata::insert_placement_failure(
            &harness.database,
            &host,
            now - minutes * MINUTE,
            PlacementFailureReason::StartDeadlineExpired,
            None,
        )
        .await?;
    }
    let health = format!("{HEALTH}?window=1h");
    let (status, body) = harness.admin_get(&health).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        start_gate_concerns(&body),
        [format!("start-gate:{}", host.id)]
    );

    let admin = harness.admin.clone();
    let (status, lifted) = harness
        .send(
            Method::POST,
            &format!("/api/v1/fleet/hosts/{}/start-gate/lift", host.id),
            Some(&admin),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{lifted}");
    assert_eq!(lifted["status"], "lifted", "{lifted}");

    // The next computation, past the 30 s cache, has no warning.
    harness.clock.advance(31 * SECOND);
    let (status, body) = harness.admin_get(&health).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        start_gate_concerns(&body).is_empty(),
        "{:?}",
        body["concerns"]
    );
    Ok(())
}
