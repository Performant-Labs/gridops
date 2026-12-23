//! #381: a newer agent never breaks against the API version that is deployed.
//!
//! The real agent of this build runs against another build's API binary,
//! named by `GRIDOPS_COMPAT_API_BIN`: before a release, the version in
//! production. The agent must hold its session, and every inventory and
//! heartbeat it sends must be accepted. Ignored by default, since it needs
//! that binary. `scripts/agent-compat-gate.sh` builds the API at the commit
//! production runs and runs this test against it; every agent rollout goes
//! through it (`docs/releasing.md`).
//!
//! Against the API from before #381, the agent's I/O readings (#363) must be
//! left out: that API refuses a sample carrying them with a 400. Against the
//! API from before #394, so must the backend's `in_memory_tmp`, which is why
//! the agent here reports a Docker backend that has it (a stand-in runtime).

use std::sync::{Arc, atomic::Ordering};

use super::{
    inventory::*,
    placement::{FakeDocker, supervisor},
    *,
};

#[tokio::test]
#[ignore = "needs GRIDOPS_COMPAT_API_BIN, the deployed API binary"]
async fn the_agent_holds_its_session_against_the_deployed_api() -> Result<()> {
    use gridops_host_agent::journal::Journal;
    use tokio::sync::oneshot;

    let api = std::env::var_os("GRIDOPS_COMPAT_API_BIN")
        .context("set GRIDOPS_COMPAT_API_BIN to the deployed API binary")?;
    let f = Fixture::with_api(api.into()).await?;
    control_plane(&f).await?;
    let journal = Journal::open(
        &f.directory
            .path()
            .join(format!("agent-{}.sqlite", Uuid::new_v4())),
    )
    .await?;
    let runtime = Arc::new(FakeDocker::default());
    runtime.in_memory_tmp.store(true, Ordering::SeqCst);
    let supervisor = supervisor(&f.origin, journal.clone(), runtime)?;
    let code = f.issue("compat-agent").await?;
    supervisor
        .enroll(code["code"].as_str().context("code")?, Some("compat-hw"))
        .await?;
    let host = journal
        .identity()
        .await?
        .context("identity")?
        .host_id
        .to_string();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(async move {
        supervisor
            .run(async {
                let _ = stopped.await;
            })
            .await
    });

    // The inventory and heartbeats after it, each accepted and stored.
    let stored = super::placement::eventually("the agent's inventory and heartbeats", || async {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_samples WHERE host_id=?")
            .bind(&host)
            .fetch_one(&f.database)
            .await?;
        Ok((count >= 5).then_some(count))
    })
    .await;
    let log = fs::read_to_string(f.directory.path().join("api.log")).unwrap_or_default();
    let refused: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("fleet request refused"))
        .collect();
    assert!(
        refused.is_empty(),
        "the deployed API refused the agent:\n{}",
        refused.join("\n")
    );
    stored?;
    let backends: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_backends WHERE host_id=?")
        .bind(&host)
        .fetch_one(&f.database)
        .await?;
    assert_eq!(backends, 1, "the agent's backend was reported");
    assert!(!running.is_finished(), "the agent kept its session");
    let sessions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM fleet_observation_sessions WHERE host_id=? AND ended_at IS NULL",
    )
    .bind(&host)
    .fetch_one(&f.database)
    .await?;
    assert_eq!(sessions, 1, "one live session");
    let _ = stop.send(());
    running.await??;
    Ok(())
}
