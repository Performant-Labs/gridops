//! #461: a pool whose limit is automatic runs as many runners as its active machines have
//! places for, through the real API binary.

use super::{
    placement::{FakeDocker, Machine, active_machine, prepared_placement, seed_pool},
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
    assert_eq!(answer.get("emptyPlaces"), None, "only the read tells");
    assert_eq!(
        capacity(&f).await?["emptyPlaces"],
        json!({"waitingJobs": 0, "machines": []})
    );
    let too_many = put(
        &f,
        CAPACITY,
        &json!({"minCount": 0, "desiredCount": 101, "automatic": true}),
    )
    .await?;
    assert_eq!(too_many.status(), StatusCode::BAD_REQUEST);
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

/// #492: the runners a machine still has when it stops taking new ones count on top of the
/// places of the others, also when the pool is saved meanwhile.
#[tokio::test]
async fn an_automatic_limit_counts_the_runners_a_draining_machine_still_has() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let one = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    budget(&f, &one, 10).await?;
    for _ in 0..2 {
        prepared_placement(&f, &one, Uuid::new_v4()).await?;
    }
    let two = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    budget(&f, &two, 10).await?;
    let automatic = json!({"minCount": 0, "desiredCount": 1, "automatic": true});
    assert_eq!(
        put(&f, CAPACITY, &automatic).await?.status(),
        StatusCode::OK
    );
    assert_eq!(limit(&f).await?, (20, true, vec![10, 10]));
    assert_eq!(capacity(&f).await?["runnersWithoutPlace"], 0);

    for state in ["draining", "paused"] {
        lifecycle(&f, &one, state).await?;
        assert_eq!(limit(&f).await?, (12, true, vec![10]), "{state}");
        assert_eq!(capacity(&f).await?["runnersWithoutPlace"], 2, "{state}");
        let saved = put(&f, CAPACITY, &automatic).await?;
        assert_eq!(saved.json::<Value>().await?["maxCount"], 12, "{state}");
    }
    lifecycle(&f, &one, "active").await?;
    assert_eq!(limit(&f).await?, (20, true, vec![10, 10]));
    // Its budget falls below what it has: the other machine keeps all its places.
    budget(&f, &one, 1).await?;
    let (stored, _, places) = limit(&f).await?;
    assert_eq!((stored, places.iter().sum::<i64>()), (12, 11));
    assert_eq!(capacity(&f).await?["runnersWithoutPlace"], 1);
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

/// Two pools on one machine each count all its places. A platform that needs the Docker socket
/// has none where the grant for it is missing, since placement would refuse it there.
#[tokio::test]
async fn an_automatic_limit_counts_shared_machines_in_full_and_only_granted_ones() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let machine = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    budget(&f, &machine, 10).await?;
    sqlx::raw_sql(
        "INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,provider,providers,labels,image,docker_image,tart_image,created_at,updated_at)
           SELECT 'merge-pool',installation_id,repository_id,'merges',scope,provider,providers,labels,image,docker_image,tart_image,2,2 FROM runner_pools WHERE id='fleet-pool';
         INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('merge-pool',10,2);",
    )
    .execute(&f.database)
    .await?;
    let profile = |socket: bool| {
        json!({
            "enabled": true, "mode": "ephemeral", "cpuMillis": 1000, "memoryMib": 1024, "diskBytes": 0,
            "platforms": [{"runtimeKind": "docker", "executionOs": "linux", "architecture": "arm64", "image": "runner:fixture", "requiresDockerSocket": socket}],
        })
    };
    let automatic = json!({"minCount": 0, "desiredCount": 1, "automatic": true});
    let saved = put(&f, "/pools/merge-pool/profile", &profile(false)).await?;
    assert_eq!(saved.status(), StatusCode::OK);
    for path in [CAPACITY, "/pools/merge-pool/capacity"] {
        let saved = put(&f, path, &automatic).await?;
        assert_eq!(saved.status(), StatusCode::OK, "{path}");
        assert_eq!(saved.json::<Value>().await?["maxCount"], 10, "{path}");
    }

    assert_eq!(
        put(&f, "/pools/fleet-pool/profile", &profile(true))
            .await?
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        limit(&f).await?,
        (1, true, vec![]),
        "no grant for the socket"
    );
    let granted = put_grant(&f, &machine).await?;
    assert_eq!(granted.status(), StatusCode::OK);
    assert_eq!(limit(&f).await?, (10, true, vec![10]), "with the grant");
    stop(machine).await
}

async fn put_grant(f: &Fixture, machine: &Machine) -> Result<Response> {
    Ok(f.admin_post(&format!(
        "/hosts/{}/grants/{}",
        machine.host, machine.target
    ))
    .json(&json!({"allowSchedule": true, "allowNative": false, "allowDockerSocket": true}))
    .send()
    .await?)
}

/// The limit can fall below the desired count, which stays. It can then still be lowered by
/// hand, one by one, but not raised.
#[tokio::test]
async fn a_desired_count_above_the_limit_can_be_lowered() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    sqlx::query(
        "UPDATE runner_pools SET min_count=0,desired_count=20,max_count=10 WHERE id='fleet-pool'",
    )
    .execute(&f.database)
    .await?;
    for (desired, status) in [
        (21, StatusCode::BAD_REQUEST),
        (19, StatusCode::OK),
        (20, StatusCode::BAD_REQUEST),
    ] {
        let scaled = f
            .client
            .post(format!(
                "{}/api/v1/runner-pools/fleet-pool/action",
                f.origin
            ))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&json!({"action": "scale", "desiredCount": desired}))
            .send()
            .await?;
        assert_eq!(scaled.status(), status, "{desired}");
    }
    Ok(())
}

/// A reading that fails is unknown, not "no empty places", and the rest is still answered.
#[tokio::test]
async fn empty_places_that_cannot_be_read_are_unknown() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    sqlx::raw_sql("ALTER TABLE gitlab_jobs RENAME TO out_of_reach")
        .execute(&f.database)
        .await?;
    let read = capacity(&f).await?;
    assert_eq!(read.get("emptyPlaces"), Some(&Value::Null), "{read}");
    assert_eq!(read["automatic"], false);
    Ok(())
}

/// The pool's form can't set an automatic limit, but can once the pool has left its machines.
#[tokio::test]
async fn the_form_sets_the_maximum_only_of_a_pool_that_is_not_kept_automatic() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let machine = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    budget(&f, &machine, 10).await?;
    let automatic = json!({"minCount": 0, "desiredCount": 1, "automatic": true});
    assert_eq!(
        put(&f, CAPACITY, &automatic).await?.status(),
        StatusCode::OK
    );

    assert_eq!(save_form(&f, 5).await?, 10, "GridOps keeps it");
    sqlx::query("UPDATE pool_execution_profiles SET enabled=0 WHERE pool_id='fleet-pool'")
        .execute(&f.database)
        .await?;
    assert_eq!(save_form(&f, 5).await?, 5, "no machines any more");
    stop(machine).await
}

/// Saves the pool's form with this maximum, and returns the one that is stored.
async fn save_form(f: &Fixture, max: i64) -> Result<i64> {
    let form = json!({
        "name": "fleet", "mode": "ephemeral", "provider": "docker", "providers": ["docker"],
        "labels": [], "image": "runner:fixture", "dockerImage": "runner:fixture",
        "desiredCount": 1, "minCount": 0, "maxCount": max, "autoscalingEnabled": true,
        "queueScaleFactor": 1, "idleTimeoutMinutes": 5, "cpuLimit": 1, "memoryLimitMb": 1024,
        "runnerGroupId": 1,
    });
    let (status, answer) = super::pool_choice::put(f, "fleet-pool", &form).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(
        sqlx::query_scalar("SELECT max_count FROM runner_pools WHERE id='fleet-pool'")
            .fetch_one(&f.database)
            .await?,
    )
}
