//! Contract tests for `GET /api/v1/fleet/job-timing` (#505): per pool, how
//! many CI jobs finished in the window, with their queue-wait and run-time
//! histograms, and nothing else.
//!
//! Against the fake source and the health state's clock, except the one that
//! compares the route with the health route over a seeded database. Who may
//! call the route with a token is in `tests/fleet_http/token_access.rs`.
//! Mounted from `fleet/mod.rs`.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use axum::http::StatusCode;
use gridops_core::fleet_health::{
    UNMANAGED,
    fake::{FIXTURE_NOW, TIMING_POOLS},
    testdata::{self, JobSeed},
};
use serde_json::{Value, json};
use sqlx::SqlitePool;

use super::health_test_support::{HEALTH, Harness, error_code, openapi};

const JOB_TIMING: &str = "/api/v1/fleet/job-timing";
const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;

fn uri(window: &str) -> String {
    format!("{JOB_TIMING}?window={window}")
}

/// The whole answer, so a key added at any level fails. The fake's rows hold
/// the second pool first, the first pool in two categories, a pool with no
/// job and an unmanaged runner's jobs: the pools come in id order, each summed
/// over its categories, and the last two are left out.
#[tokio::test]
async fn the_answer_has_the_counts_and_histograms_per_pool_and_nothing_else() -> Result<()> {
    let harness = Harness::new().await?;
    let (status, body) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "window": "24h",
            "generatedAt": FIXTURE_NOW,
            "from": FIXTURE_NOW - 24 * HOUR,
            "to": FIXTURE_NOW,
            "bucketLowerBoundsMs":
                [0, 10_000, 30_000, 60_000, 120_000, 300_000, 600_000, 1_200_000, 2_400_000],
            "pools": [
                {
                    "poolId": TIMING_POOLS[0],
                    "jobs": 7,
                    "waitHistogram": [4, 1, 1, 0, 0, 0, 0, 0, 1],
                    "durationHistogram": [0, 0, 1, 1, 1, 3, 1, 0, 0],
                },
                {
                    "poolId": TIMING_POOLS[1],
                    "jobs": 4,
                    "waitHistogram": [1, 1, 1, 1, 0, 0, 0, 0, 0],
                    "durationHistogram": [0, 0, 0, 0, 0, 0, 1, 1, 2],
                },
            ],
        })
    );
    Ok(())
}

/// The window starts at the first whole hour inside it, as health's does, and
/// ends now; without `window` it is 24 h.
#[tokio::test]
async fn the_bounds_are_the_windows_whole_hours_up_to_now() -> Result<()> {
    let harness = Harness::new().await?;
    let now = FIXTURE_NOW + 10 * MINUTE;
    harness.clock.set(now);
    for (request, window, from) in [
        (uri("1h"), "1h", FIXTURE_NOW),
        (JOB_TIMING.to_owned(), "24h", FIXTURE_NOW - 23 * HOUR),
        (uri("7d"), "7d", FIXTURE_NOW - 167 * HOUR),
    ] {
        let (status, body) = harness.admin_get(&request).await?;
        assert_eq!(status, StatusCode::OK, "{request}: {body}");
        assert_eq!(
            (
                &body["window"],
                &body["from"],
                &body["to"],
                &body["generatedAt"]
            ),
            (&json!(window), &json!(from), &json!(now), &json!(now)),
            "{request}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_bad_query_is_a_400_naming_the_windows_and_reads_nothing() -> Result<()> {
    let harness = Harness::new().await?;
    for query in [
        "window=30d",
        "window=24H",
        "window=",
        "window=24h&pool=any",
        "limit=1",
    ] {
        let (status, body) = harness.admin_get(&format!("{JOB_TIMING}?{query}")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert_eq!(error_code(&body), Some("invalid_request"), "{query}");
        for allowed in ["1h", "24h", "7d"] {
            assert!(
                body["details"].to_string().contains(allowed),
                "{query}: the 400 names {allowed}: {body}"
            );
        }
    }
    assert_eq!(harness.source.timing_calls(), 0);
    Ok(())
}

#[tokio::test]
async fn callers_without_access_are_refused_and_read_nothing() -> Result<()> {
    let harness = Harness::new().await?;
    let member = harness.member.clone();
    for (cookie, expected, code) in [
        (None, StatusCode::UNAUTHORIZED, "unauthenticated"),
        (Some(member.as_str()), StatusCode::FORBIDDEN, "forbidden"),
    ] {
        let (status, body) = harness.get_as(&uri("24h"), cookie).await?;
        assert_eq!(status, expected, "{body}");
        assert_eq!(error_code(&body), Some(code));
    }
    assert_eq!(harness.source.timing_calls(), 0);
    Ok(())
}

/// A poller costs one read per window every 30 s, and never health's reads.
#[tokio::test]
async fn an_answer_is_served_for_30_seconds_per_window() -> Result<()> {
    let harness = Harness::new().await?;
    let (status, first) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    harness.clock.advance(29 * SECOND);
    let (_, again) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(again, first);
    assert_eq!(harness.source.timing_calls(), 1, "served from the cache");

    let (_, week) = harness.admin_get(&uri("7d")).await?;
    assert_eq!(week["window"], "7d", "each window has its own answer");
    assert_eq!(harness.source.timing_calls(), 2);

    harness.clock.advance(SECOND);
    let (_, later) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(later["generatedAt"], json!(FIXTURE_NOW + 30 * SECOND));
    assert_eq!(harness.source.timing_calls(), 3);
    assert_eq!(
        (harness.source.windowed_calls(), harness.source.live_calls()),
        (0, 0)
    );
    Ok(())
}

/// A failure is a 503, never the last answer, and the window is not computed
/// again for 30 s. It does not touch the health route's own cache.
#[tokio::test]
async fn a_failing_source_is_a_503_and_is_not_asked_again_for_30_seconds() -> Result<()> {
    let harness = Harness::new().await?;
    let (status, fresh) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(status, StatusCode::OK, "{fresh}");

    harness.source.set_failing(true);
    harness.clock.advance(29 * SECOND);
    let (status, body) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(status, StatusCode::OK, "still under 30 s old: {body}");
    assert_eq!(body, fresh);

    harness.clock.advance(SECOND);
    let (status, body) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(error_code(&body), Some("dependency_unavailable"));
    assert_eq!(harness.source.timing_calls(), 2);

    harness.source.set_failing(false);
    harness.clock.advance(29 * SECOND);
    let (status, body) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(harness.source.timing_calls(), 2, "29 s on: not asked again");
    let (status, health) = harness.admin_get(&format!("{HEALTH}?window=24h")).await?;
    assert_eq!(status, StatusCode::OK, "{health}");
    assert_eq!(health["stale"], false);

    harness.clock.advance(SECOND);
    let (status, body) = harness.admin_get(&uri("24h")).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(harness.source.timing_calls(), 3);
    Ok(())
}

#[tokio::test]
async fn a_computation_over_2_seconds_is_a_503_and_is_not_repeated_for_30_seconds() -> Result<()> {
    let harness = Harness::new().await?;
    harness.source.hold();
    let started = Instant::now();
    let (status, body) =
        tokio::time::timeout(Duration::from_secs(5), harness.admin_get(&uri("1h")))
            .await
            .context("the request hung with the source")??;
    let waited = started.elapsed();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(error_code(&body), Some("dependency_unavailable"));
    assert!(
        waited >= Duration::from_millis(1_900) && waited < Duration::from_secs(4),
        "given up on after 2 s, not {waited:?}"
    );

    harness.source.release();
    harness.clock.advance(29 * SECOND);
    let (status, body) = harness.admin_get(&uri("1h")).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(harness.source.timing_calls(), 1);
    Ok(())
}

/// A row of the hourly rollup: `jobs` jobs, all waiting under 10 s and all
/// running 1 to 2 min.
async fn rolled(
    db: &SqlitePool,
    hour: i64,
    host: &str,
    pool: &str,
    category: &str,
    jobs: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO fleet_health_hourly (hour,host_id,pool_id,category,job_count,completed_count,
           infra_failure_count,duration_ms_sum,cpu_seconds_sum,queue_wait_histogram,duration_histogram,computed_at)
         VALUES (?1,?2,?3,?4,?5,?5,0,?5*60000,1.0,?6,?7,1)",
    )
    .bind(hour)
    .bind(host)
    .bind(pool)
    .bind(category)
    .bind(jobs)
    .bind(json!([jobs, 0, 0, 0, 0, 0, 0, 0, 0]).to_string())
    .bind(json!([0, 0, 0, jobs, 0, 0, 0, 0, 0]).to_string())
    .execute(db)
    .await?;
    Ok(())
}

fn sum(counts: &Value) -> Result<i64> {
    counts
        .as_array()
        .context("not a list")?
        .iter()
        .map(|count| count.as_i64().context("not a count"))
        .sum()
}

/// One seeded database for both routes, with rolled hours and hours computed
/// live: in every window the pools' jobs are the jobs health reports over its
/// categories, less the unmanaged ones the fixture holds.
#[tokio::test]
async fn the_pools_add_up_to_healths_jobs_on_managed_runners() -> Result<()> {
    let harness = Harness::with_database_source().await?;
    let db = &harness.database;
    let now = FIXTURE_NOW + 10 * MINUTE;
    harness.clock.set(now);
    let fleet = testdata::seed_fleet(db).await?;
    let pool = fleet.pool_id.as_str();
    // Sorts before the seeded pool's id.
    let other = "00000000-0000-4000-8000-0000000000b0";
    let host = |name: &str| fleet.host(name).map(|host| host.id.clone());
    let (i, e, c) = (host("host-i")?, host("host-e")?, host("host-c")?);

    rolled(db, FIXTURE_NOW - 5 * HOUR, &i, pool, "test", 3).await?;
    rolled(db, FIXTURE_NOW - 5 * HOUR, &e, other, "build", 2).await?;
    rolled(db, FIXTURE_NOW - 5 * HOUR, UNMANAGED, UNMANAGED, "other", 4).await?;
    // The hour the 24 h window starts inside: only the 7 d window has it.
    rolled(db, FIXTURE_NOW - 24 * HOUR, &i, pool, "test", 7).await?;

    let job = |id, name, host: Option<&String>, wait, run, completed| {
        let started = completed - run;
        JobSeed::completed(id, name, host.cloned(), started - wait, started, completed)
    };
    let in_progress = FIXTURE_NOW + 5 * MINUTE;
    let in_grace = FIXTURE_NOW - 20 * MINUTE;
    let gitlab = JobSeed {
        gitlab: true,
        ..job(4, "build image", Some(&c), MINUTE, 30 * MINUTE, in_grace)
    };
    testdata::insert_jobs(
        db,
        &fleet,
        &[
            job(
                1,
                "unit tests",
                Some(&i),
                10 * SECOND,
                2 * MINUTE,
                in_progress,
            ),
            job(2, "unit tests", None, SECOND, MINUTE, in_progress),
            job(3, "lint", Some(&e), SECOND, MINUTE, in_grace),
            gitlab,
        ],
    )
    .await?;

    for (window, expected, unmanaged) in [
        ("1h", vec![(pool, 1)], 1),
        ("24h", vec![(other, 2), (pool, 6)], 5),
        ("7d", vec![(other, 2), (pool, 13)], 5),
    ] {
        let (status, body) = harness.admin_get(&uri(window)).await?;
        assert_eq!(status, StatusCode::OK, "{window}: {body}");
        let pools = body["pools"].as_array().context("pools")?;
        let jobs: Vec<(&str, i64)> = pools
            .iter()
            .map(|pool| {
                Ok((
                    pool["poolId"].as_str().context("poolId")?,
                    pool["jobs"].as_i64().context("jobs")?,
                ))
            })
            .collect::<Result<_>>()?;
        assert_eq!(jobs, expected, "{window}");
        for (pool, (_, jobs)) in pools.iter().zip(&jobs) {
            assert_eq!(sum(&pool["waitHistogram"])?, *jobs, "{window}: {pool}");
            assert_eq!(sum(&pool["durationHistogram"])?, *jobs, "{window}: {pool}");
        }

        let (status, health) = harness
            .admin_get(&format!("{HEALTH}?window={window}"))
            .await?;
        assert_eq!(status, StatusCode::OK, "{window}: {health}");
        let all: i64 = health["fleet"]["categories"]
            .as_array()
            .context("categories")?
            .iter()
            .filter_map(|category| category["jobs"].as_i64())
            .sum();
        let managed: i64 = jobs.iter().map(|(_, jobs)| jobs).sum();
        assert_eq!(managed, all - unmanaged, "{window}");
        if window == "24h" {
            let seeded = pools.last().context("the seeded pool")?;
            assert_eq!(seeded["waitHistogram"], json!([4, 1, 0, 1, 0, 0, 0, 0, 0]));
            assert_eq!(
                seeded["durationHistogram"],
                json!([0, 0, 0, 4, 1, 0, 0, 1, 0])
            );
        }
    }
    Ok(())
}

/// The `OpenAPI` document: who may call the route (the drift tests hold it
/// against the scope table), its one parameter, its answers, and the scope
/// among those a refusal can name.
#[test]
fn openapi_describes_the_route_and_its_scope() -> Result<()> {
    let spec = openapi()?;
    let operation = spec["paths"][JOB_TIMING]
        .get("get")
        .with_context(|| format!("OpenAPI has no get {JOB_TIMING}"))?;
    assert_eq!(
        operation["security"],
        json!([{"bearerAuth": ["timing:read"]}, {"cookieAuth": []}])
    );
    let parameters = operation["parameters"].as_array().context("parameters")?;
    assert_eq!(parameters.len(), 1);
    assert_eq!(parameters[0]["name"], "window");
    assert_eq!(parameters[0]["schema"]["enum"], json!(["1h", "24h", "7d"]));
    assert_eq!(parameters[0]["schema"]["default"], "24h");
    for status in ["200", "400", "401", "403", "503"] {
        assert!(
            operation["responses"][status].is_object(),
            "GET {JOB_TIMING} documents {status}"
        );
    }
    let named = spec["components"]["schemas"]["ErrorDetails"]["oneOf"]
        .as_array()
        .context("ErrorDetails")?
        .iter()
        .find_map(|details| details["properties"]["requiredScope"]["enum"].as_array())
        .context("no requiredScope enum")?;
    assert_eq!(named.last(), Some(&json!("timing:read")));
    Ok(())
}
