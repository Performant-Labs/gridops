//! #461: a pool whose limit is automatic runs as many runners as its active machines have
//! places for, through the real API binary.

use super::{
    placement::{FakeDocker, Machine, active_machine, seed_pool},
    *,
};
use std::sync::Arc;

const CAPACITY: &str = "/pools/fleet-pool/capacity";

async fn put(f: &Fixture, path: &str, body: &Value) -> Result<Response> {
    Ok(f.client
        .put(f.url(path))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
        .json(body)
        .send()
        .await?)
}

async fn capacity(f: &Fixture) -> Result<Value> {
    Ok(f.client
        .get(f.url(CAPACITY))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// The limit the pool runs by, whether it is automatic, and the places per machine.
async fn limit(f: &Fixture) -> Result<(i64, bool, Vec<i64>)> {
    let stored: i64 =
        sqlx::query_scalar("SELECT max_count FROM runner_pools WHERE id='fleet-pool'")
            .fetch_one(&f.database)
            .await?;
    let read = capacity(f).await?;
    assert_eq!(read["maxCount"], stored, "{read}");
    let places = read["machines"]
        .as_array()
        .context("machines")?
        .iter()
        .map(|machine| machine["places"].as_i64().context("places"))
        .collect::<Result<_>>()?;
    Ok((stored, read["automatic"] == true, places))
}

/// Gives the machine room for `places` runners of the pool, which reserve 1000 and 1024.
/// Memory is what limits it, processors have one place more.
async fn budget(f: &Fixture, machine: &Machine, places: i64) -> Result<()> {
    let host = machine.host.to_string();
    // What the test machine reports is the ceiling; it need not be real here.
    sqlx::query(
        "UPDATE fleet_observed_domains SET cpu_millis=64000,memory_mib=65536 WHERE host_id=?",
    )
    .bind(&host)
    .execute(&f.database)
    .await?;
    let saved = put(
        f,
        &format!("/hosts/{host}/budget"),
        &json!({"cpuMillis": (places + 1) * 1000, "memoryMib": places * 1024 + 1000}),
    )
    .await?;
    assert_eq!(saved.status(), StatusCode::OK);
    Ok(())
}

async fn lifecycle(f: &Fixture, machine: &Machine, state: &str) -> Result<()> {
    let host = machine.host.to_string();
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM fleet_hosts WHERE id=?")
        .bind(&host)
        .fetch_one(&f.database)
        .await?;
    let saved = f
        .admin_post(&format!("/hosts/{host}/lifecycle"))
        .json(&json!({"expectedRevision": revision, "lifecycle": state}))
        .send()
        .await?;
    assert_eq!(saved.status(), StatusCode::OK, "{state}");
    Ok(())
}

async fn stop(machine: Machine) -> Result<()> {
    let _ = machine.stop.send(());
    machine.running.await??;
    Ok(())
}

#[tokio::test]
async fn an_automatic_limit_follows_the_places_of_the_active_machines() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let one = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    let two = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    budget(&f, &one, 10).await?;
    budget(&f, &two, 10).await?;

    // A fixed limit stays what someone set, whatever the machines have.
    let fixed = put(
        &f,
        CAPACITY,
        &json!({"minCount": 0, "desiredCount": 1, "maxCount": 16}),
    )
    .await?;
    assert_eq!(fixed.status(), StatusCode::OK);
    budget(&f, &two, 9).await?;
    budget(&f, &two, 10).await?;
    let (stored, automatic, places) = limit(&f).await?;
    assert_eq!((stored, automatic, places), (16, false, vec![10, 10]));

    let switched = put(
        &f,
        CAPACITY,
        &json!({"minCount": 0, "desiredCount": 1, "automatic": true}),
    )
    .await?;
    assert_eq!(switched.status(), StatusCode::OK);
    let answer: Value = switched.json().await?;
    assert_eq!(
        (&answer["maxCount"], &answer["automatic"]),
        (&json!(20), &json!(true))
    );
    assert_eq!(limit(&f).await?, (20, true, vec![10, 10]));

    // It follows a machine that drains and comes back, with no request about the pool.
    lifecycle(&f, &one, "draining").await?;
    assert_eq!(limit(&f).await?, (10, true, vec![10]), "one drains");
    lifecycle(&f, &one, "active").await?;
    assert_eq!(limit(&f).await?.0, 20, "and is active again");

    budget(&f, &one, 11).await?;
    assert_eq!(limit(&f).await?.0, 21, "a budget with a place more");

    // Neither a heartbeat that is missing nor pressure moves it.
    sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=1,authority_expires_at=1,pressure_state='pressured' WHERE id=?")
        .bind(one.host.to_string())
        .execute(&f.database)
        .await?;
    budget(&f, &two, 10).await?;
    assert_eq!(limit(&f).await?.0, 21, "a machine out of touch");

    // The pool's reservation counts, and a save of the profile keeps the switch.
    let saved = put(
        &f,
        "/pools/fleet-pool/profile",
        &json!({
            "enabled": true, "mode": "ephemeral", "cpuMillis": 1000, "memoryMib": 2048, "diskBytes": 0,
            "platforms": [{"runtimeKind": "docker", "executionOs": "linux", "architecture": "arm64", "image": "runner:fixture"}],
        }),
    )
    .await?;
    assert_eq!(saved.status(), StatusCode::OK);
    let (stored, automatic, places) = limit(&f).await?;
    assert_eq!((stored, automatic), (10, true), "{places:?}");

    // With no machine left the limit is one, not nothing.
    lifecycle(&f, &one, "draining").await?;
    lifecycle(&f, &two, "draining").await?;
    assert_eq!(limit(&f).await?, (1, true, vec![]));

    // A number makes it fixed again.
    let fixed = put(
        &f,
        CAPACITY,
        &json!({"minCount": 0, "desiredCount": 1, "maxCount": 7}),
    )
    .await?;
    assert_eq!(fixed.status(), StatusCode::OK);
    lifecycle(&f, &one, "active").await?;
    let (stored, automatic, _) = limit(&f).await?;
    assert_eq!((stored, automatic), (7, false));

    stop(one).await?;
    stop(two).await
}

#[tokio::test]
async fn an_automatic_limit_needs_machines_and_takes_no_number() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let before = capacity(&f).await?;
    for body in [
        // The pool has no fleet profile yet.
        json!({"minCount": 0, "desiredCount": 1, "automatic": true}),
        json!({"minCount": 0, "desiredCount": 1, "maxCount": 4, "automatic": true}),
        json!({"minCount": 0, "desiredCount": 1, "automatic": false}),
        json!({"minCount": 0, "desiredCount": 1}),
    ] {
        let refused = put(&f, CAPACITY, &body).await?;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(capacity(&f).await?, before);
    Ok(())
}
