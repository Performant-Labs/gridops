//! #394: an agent that can keep a runner's `/tmp` in memory never breaks against an older API.
//!
//! The agent declares the ability in its Docker backend's capabilities. An API from before #394
//! refuses a report with a field it doesn't know, so the agent sends it only on a session that
//! negotiated protocol version 3, in the first inventory and in every refresh.
//!
//! Also here: what the API answers when it refuses the pool's setting.

use std::sync::{Arc, atomic::Ordering};

use anyhow::ensure;
use gridops_host_agent::{helper::RuntimeHelper as _, journal::Journal};

use super::{
    inventory::control_plane,
    placement::{FakeDocker, run, seed_pool, supervisor},
    *,
};

/// Longer than the agent's 30 s between inventories, with room for a busy test runner.
const PAST_AN_INVENTORY_REFRESH: Duration = Duration::from_secs(60);

/// The capabilities the server stored for the agent's one backend and when, once it has an
/// inventory received after `after`.
async fn stored_capabilities(f: &Fixture, host: &str, after: i64) -> Result<(Value, i64)> {
    let deadline = tokio::time::Instant::now() + PAST_AN_INVENTORY_REFRESH;
    loop {
        let row: Option<(String, i64)> = sqlx::query_as(
            "SELECT b.capabilities_json,h.last_inventory_at FROM host_backends b
               JOIN fleet_hosts h ON h.id=b.host_id
              WHERE h.id=? AND h.last_inventory_at>?",
        )
        .bind(host)
        .bind(after)
        .fetch_optional(&f.database)
        .await?;
        if let Some((capabilities, received)) = row {
            return Ok((serde_json::from_str(&capabilities)?, received));
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "no inventory with a backend after {after}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn the_agent_declares_an_in_memory_tmp_only_to_a_server_on_protocol_3() -> Result<()> {
    for (protocol, declared) in [(3, true), (2, false)] {
        let f = Fixture::new().await?;
        control_plane(&f).await?;
        sqlx::query("UPDATE fleet_control_plane SET protocol_max=?")
            .bind(protocol)
            .execute(&f.database)
            .await?;
        let runtime = Arc::new(FakeDocker::default());
        runtime.in_memory_tmp.store(true, Ordering::SeqCst);
        ensure!(
            !runtime.backends().await.is_empty(),
            "a backend can't declare in_memory_tmp: its capabilities don't parse"
        );
        let journal = Journal::open(&f.directory.path().join("agent.sqlite")).await?;
        let supervisor = supervisor(&f.origin, journal.clone(), runtime)?;
        let code = f.issue("in-memory-tmp-agent").await?;
        supervisor
            .enroll(code["code"].as_str().context("code")?, None)
            .await?;
        let host = journal
            .identity()
            .await?
            .context("identity")?
            .host_id
            .to_string();
        let (stop, running) = run(supervisor);

        let expected = declared.then_some(json!(true));
        let (first, received) = stored_capabilities(&f, &host, 0).await?;
        assert_eq!(
            first.get("in_memory_tmp"),
            expected.as_ref(),
            "protocol {protocol}: {first}"
        );
        if !declared {
            // The refresh is built apart from the first inventory: one that carried the field
            // would cost an older server's machine its session half a minute after connecting.
            let (refreshed, _) = stored_capabilities(&f, &host, received).await?;
            assert_eq!(refreshed.get("in_memory_tmp"), None, "{refreshed}");
            let sessions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM fleet_observation_sessions WHERE host_id=?",
            )
            .bind(&host)
            .fetch_one(&f.database)
            .await?;
            assert_eq!(sessions, 1, "the agent kept its first session");
        }
        let _ = stop.send(());
        running.await??;
    }
    Ok(())
}

/// A refusal of the size names it (#502), also when the save only lowers the pool's memory and
/// sends neither setting: a bare "invalid request" would not say what is in the way.
#[tokio::test]
async fn a_save_with_an_in_memory_tmp_size_that_does_not_fit_is_refused_naming_it() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let save = |memory_mib: u32, tmp: Option<bool>, size: Option<u32>| {
        let mut body = json!({
            "enabled": true, "mode": "ephemeral", "cpuMillis": 1000, "memoryMib": memory_mib,
            "diskBytes": 0,
            "platforms": [{"runtimeKind": "docker", "executionOs": "linux", "architecture": "arm64"}],
        });
        if let Some(tmp) = tmp {
            body["inMemoryTmp"] = json!(tmp);
        }
        if let Some(size) = size {
            body["inMemoryTmpMib"] = json!(size);
        }
        f.client
            .put(f.url("/pools/fleet-pool/profile"))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&body)
            .send()
    };
    assert_eq!(save(4096, Some(true), None).await?.status(), StatusCode::OK);

    for (why, memory_mib, size) in [
        ("only the memory is lowered", 1024, None),
        ("zero", 4096, Some(0)),
        ("over half of the memory", 4096, Some(2049)),
    ] {
        let response = save(memory_mib, None, size).await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{why}");
        let body: Value = response.json().await?;
        assert_eq!(body["details"]["field"], "inMemoryTmpMib", "{why}: {body}");
    }
    Ok(())
}
