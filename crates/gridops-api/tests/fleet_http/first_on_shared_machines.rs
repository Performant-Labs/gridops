//! #461: a pool's `firstOnSharedMachines`, through the real API binary: off by default,
//! kept by a save that leaves it out, and shown by every read.

use super::{placement::seed_pool, *};

const PROFILE: &str = "/pools/fleet-pool/profile";

/// A Linux platform to save. Without an `id` it is a new one.
fn platform(architecture: &str, id: Option<&Value>) -> Value {
    let mut platform = json!({
        "runtimeKind": "docker", "executionOs": "linux", "architecture": architecture, "image": "runner:fixture",
    });
    if let Some(id) = id {
        platform["id"] = id.clone();
    }
    platform
}

async fn save(f: &Fixture, first: Option<bool>, platforms: &[Value]) -> Result<Value> {
    let mut body = json!({
        "enabled": true, "mode": "ephemeral", "cpuMillis": 1000, "memoryMib": 1024, "diskBytes": 0,
        "platforms": platforms,
    });
    if let Some(first) = first {
        body["firstOnSharedMachines"] = json!(first);
    }
    let response = f
        .client
        .put(f.url(PROFILE))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
        .json(&body)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let saved: Value = response.json().await?;
    let read: Value = f
        .client
        .get(f.url(PROFILE))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        saved["item"]["firstOnSharedMachines"], read["item"]["firstOnSharedMachines"],
        "the save's answer and the read"
    );
    Ok(read["item"].clone())
}

#[tokio::test]
async fn a_pool_is_made_first_on_shared_machines_through_its_profile() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let new = save(&f, None, &[platform("arm64", None)]).await?;
    assert_eq!(new["firstOnSharedMachines"], false, "off by default");

    let arm64 = platform("arm64", Some(&new["platforms"][0]["id"]));
    let on = save(&f, Some(true), std::slice::from_ref(&arm64)).await?;
    assert_eq!(on["firstOnSharedMachines"], true);
    // The requests that wait name the profile's revision: the switch leaves it.
    assert_eq!(on["platforms"][0]["id"], new["platforms"][0]["id"]);
    assert_eq!(
        on["platforms"][0]["revision"], new["platforms"][0]["revision"],
        "the switch alone is no new revision"
    );

    // The web form leaves it out: it stays, for a platform added by that save too.
    let kept = save(&f, None, &[arm64.clone(), platform("x64", None)]).await?;
    assert_eq!(kept["firstOnSharedMachines"], true);
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT config_json FROM pool_execution_profiles WHERE pool_id='fleet-pool' AND archived_at IS NULL",
    )
    .fetch_all(&f.database)
    .await?;
    assert_eq!(
        stored, [r#"{"first_on_shared_machines":true}"#; 2],
        "every platform of the pool"
    );

    let off = save(&f, Some(false), &[arm64, platform("x64", None)]).await?;
    assert_eq!(off["firstOnSharedMachines"], false);
    let audited: Vec<Option<bool>> = sqlx::query_scalar(
        "SELECT json_extract(metadata,'$.firstOnSharedMachines') FROM audit_events
          WHERE action='fleet.pool.profile_saved' ORDER BY created_at,rowid",
    )
    .fetch_all(&f.database)
    .await?;
    assert_eq!(audited, [None, Some(true), None, Some(false)]);
    Ok(())
}
