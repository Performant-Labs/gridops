//! The administrator's repair takes a `running` placement whose machine was
//! lost (#422): the machine has said nothing for the queue timeout, or the
//! placement belongs to an earlier epoch of it. Nothing else can settle such
//! a placement (a cleanup addressed by placement would have the agent answer
//! "nothing exists" while the container may still run), so it holds its
//! pool's place and its share of the machine's budget until an administrator
//! says the machine is gone. A `running` placement on a healthy machine is
//! never offered.

use serde_json::{Value, json};

use super::*;
use crate::fleet::{admission::MANAGED_RUNNER_COUNT, ids::PlacementId};

const MINUTE: i64 = 60_000;
/// The fixture's running placement: the repair is asked for it by a UUID.
const PLACEMENT: &str = "42200000-0000-4000-8000-000000000001";

fn wall_clock() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis()),
    )
    .unwrap_or(0)
}

/// A machine with one `running` placement (and its allocation) whose last
/// heartbeat was `silent_for` ago. Timestamps follow the wall clock, since
/// the silence is read from the database's own clock.
async fn machine_with_running_placement(silent_for: i64) -> Result<(Fixture, HostId)> {
    let now = wall_clock();
    let fixture = Fixture::new(now).await?;
    fixture.install_target().await?;
    let host = fixture
        .consume(&fixture.issue_empty("lost-running").await?)
        .await?
        .host_id;
    sqlx::query(
        "UPDATE fleet_hosts SET enrollment_state='approved',lifecycle_state='active',
           last_heartbeat_at=?,last_inventory_at=? WHERE id=?",
    )
    .bind(now - silent_for)
    .bind(now - silent_for)
    .bind(host.to_string())
    .execute(&fixture.pool)
    .await?;
    fixture.seed_history_as(host, PLACEMENT).await?;
    Ok((fixture, host))
}

fn placement_id() -> Result<PlacementId> {
    Ok(PlacementId::try_new(Uuid::parse_str(PLACEMENT)?)?)
}

/// A second approved machine with nothing on it.
async fn another_machine(fixture: &Fixture) -> Result<HostId> {
    let host = fixture
        .consume_registration(
            &fixture.issue_empty("another").await?,
            HostRegistration::new("another-host", ExecutionOs::Linux, Architecture::X64, None)?,
        )
        .await?
        .host_id;
    sqlx::query(
        "UPDATE fleet_hosts SET enrollment_state='approved',lifecycle_state='active',
           last_heartbeat_at=? WHERE id=?",
    )
    .bind(wall_clock())
    .bind(host.to_string())
    .execute(&fixture.pool)
    .await?;
    Ok(host)
}

/// The machine recovered (the administrator's recovery code, consumed by a
/// new enrollment): its epoch moves on, and it sends heartbeats again, but
/// the placement is of the epoch before.
async fn recover(fixture: &Fixture, host: HostId) -> Result<()> {
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM fleet_hosts WHERE id=?")
        .bind(host.to_string())
        .fetch_one(&fixture.pool)
        .await?;
    let RecoveryIssue::Created(issue) = fixture
        .service
        .recover_host(
            &Fixture::principal(),
            RecoverHost {
                host_id: host,
                expected_revision: Revision::new(u64::try_from(revision)?)?,
                idempotency_key: "lost-running-recovery".to_owned(),
            },
        )
        .await?
    else {
        anyhow::bail!("the recovery was a replay");
    };
    fixture.consume_recovery(&issue).await?;
    sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=? WHERE id=?")
        .bind(wall_clock())
        .bind(host.to_string())
        .execute(&fixture.pool)
        .await?;
    Ok(())
}

async fn listed(fixture: &Fixture, host: HostId) -> Result<Vec<Value>> {
    let items = fixture
        .service
        .unconfirmed_placements(&Fixture::principal(), host)
        .await?;
    Ok(items
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<_, _>>()?)
}

async fn repair(fixture: &Fixture, host: HostId) -> Result<Vec<PlacementId>> {
    Ok(fixture
        .service
        .repair_unconfirmed(&Fixture::principal(), host, &[placement_id()?])
        .await?)
}

async fn state(fixture: &Fixture) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT state FROM workload_placements WHERE id=?")
            .bind(PLACEMENT)
            .fetch_one(&fixture.pool)
            .await?,
    )
}

/// What the pool and the machine still hold for the placement: the pool's
/// place as admission counts it, and the unreleased allocations.
async fn held(fixture: &Fixture) -> Result<(i64, i64)> {
    let places: i64 = sqlx::query_scalar(MANAGED_RUNNER_COUNT)
        .bind("registry-pool")
        .fetch_one(&fixture.pool)
        .await?;
    let allocations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM capacity_allocations WHERE placement_id=? AND state!='released'",
    )
    .bind(PLACEMENT)
    .fetch_one(&fixture.pool)
    .await?;
    Ok((places, allocations))
}

fn only(items: &[Value]) -> Result<&Value> {
    match items {
        [item] => Ok(item),
        other => anyhow::bail!("expected one listed placement, got {other:?}"),
    }
}

/// The placement as the repair is offered for it, or nothing.
async fn offered(fixture: &Fixture, host: HostId) -> Result<Option<String>> {
    Ok(listed(fixture, host)
        .await?
        .iter()
        .find(|item| item["placementId"] == PLACEMENT)
        .and_then(|item| item["repair"].as_str().map(str::to_owned)))
}

#[tokio::test]
async fn a_running_placement_on_a_machine_silent_for_eleven_minutes_is_released_by_the_repair()
-> Result<()> {
    let (fixture, host) = machine_with_running_placement(11 * MINUTE).await?;
    assert_eq!(held(&fixture).await?, (1, 1), "it holds a place and budget");

    // Offered, with the repair that releases it on the administrator's word.
    let items = listed(&fixture, host).await?;
    let item = only(&items)?;
    assert_eq!(item["placementId"], PLACEMENT);
    assert_eq!(item["repair"], "release_lost");
    assert_eq!(item["poolId"], "registry-pool");
    assert!(item["command"].is_null(), "no command is waiting: {item}");

    let repaired = repair(&fixture, host).await?;
    assert_eq!(repaired.len(), 1);

    assert_eq!(state(&fixture).await?, "failed");
    assert_eq!(
        held(&fixture).await?,
        (0, 0),
        "the pool's place and the machine's budget are free again"
    );
    let (detail, actor): (String, Option<String>) = sqlx::query_as(
        "SELECT detail_json,actor_user_id FROM fleet_events WHERE placement_id=? AND kind='placement_failed'",
    )
    .bind(PLACEMENT)
    .fetch_one(&fixture.pool)
    .await?;
    let detail: Value = serde_json::from_str(&detail)?;
    assert_eq!(detail["reason"], "operator_released");
    assert!(
        detail["message"]
            .as_str()
            .is_some_and(|message| message.contains("machine")),
        "the message says the machine was lost: {detail}"
    );
    assert_eq!(actor.as_deref(), Some(ADMIN));
    // The audit entry is the one an uncertain release writes.
    let audit: String = sqlx::query_scalar(
        "SELECT metadata FROM audit_events WHERE action='fleet.placement.repaired' AND target_id=?",
    )
    .bind(PLACEMENT)
    .fetch_one(&fixture.pool)
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&audit)?,
        json!({"repair": "release", "cancelled": []})
    );

    // Repeating it changes nothing, and nothing is listed any more.
    assert!(repair(&fixture, host).await?.is_empty());
    assert!(listed(&fixture, host).await?.is_empty());
    let failures: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM fleet_events WHERE placement_id=? AND kind='placement_failed'",
    )
    .bind(PLACEMENT)
    .fetch_one(&fixture.pool)
    .await?;
    assert_eq!(failures, 1);
    fixture.close().await
}

#[tokio::test]
async fn a_machine_silent_for_nine_minutes_is_not_lost_and_its_placement_is_refused() -> Result<()>
{
    let (fixture, host) = machine_with_running_placement(9 * MINUTE).await?;

    assert_eq!(offered(&fixture, host).await?, None);
    assert!(repair(&fixture, host).await?.is_empty());

    assert_eq!(state(&fixture).await?, "running");
    assert_eq!(held(&fixture).await?, (1, 1));
    let audited: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE action='fleet.placement.repaired'")
            .fetch_one(&fixture.pool)
            .await?;
    assert_eq!(audited, 0, "a refused repair leaves no trace");
    fixture.close().await
}

#[tokio::test]
async fn a_machine_never_heard_from_counts_as_silent() -> Result<()> {
    let (fixture, host) = machine_with_running_placement(0).await?;
    sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=NULL WHERE id=?")
        .bind(host.to_string())
        .execute(&fixture.pool)
        .await?;

    assert_eq!(
        offered(&fixture, host).await?.as_deref(),
        Some("release_lost")
    );
    assert_eq!(repair(&fixture, host).await?.len(), 1);
    assert_eq!(held(&fixture).await?, (0, 0));
    fixture.close().await
}

#[tokio::test]
async fn a_placement_of_an_earlier_epoch_is_released_though_the_machine_sends_heartbeats()
-> Result<()> {
    let (fixture, host) = machine_with_running_placement(MINUTE / 2).await?;
    assert_eq!(offered(&fixture, host).await?, None, "healthy until it is recovered");
    recover(&fixture, host).await?;

    assert_eq!(
        offered(&fixture, host).await?.as_deref(),
        Some("release_lost")
    );
    assert_eq!(repair(&fixture, host).await?.len(), 1);

    assert_eq!(state(&fixture).await?, "failed");
    assert_eq!(held(&fixture).await?, (0, 0));
    fixture.close().await
}

#[tokio::test]
async fn a_running_placement_on_a_healthy_machine_is_refused() -> Result<()> {
    let (fixture, host) = machine_with_running_placement(MINUTE / 2).await?;

    assert_eq!(offered(&fixture, host).await?, None);
    assert!(repair(&fixture, host).await?.is_empty());

    assert_eq!(state(&fixture).await?, "running");
    assert_eq!(held(&fixture).await?, (1, 1));
    fixture.close().await
}

#[tokio::test]
async fn another_machines_placement_is_not_repaired_through_this_one() -> Result<()> {
    let (fixture, _lost) = machine_with_running_placement(11 * MINUTE).await?;
    let other = another_machine(&fixture).await?;

    assert!(listed(&fixture, other).await?.is_empty());
    assert!(repair(&fixture, other).await?.is_empty());

    assert_eq!(state(&fixture).await?, "running");
    assert_eq!(held(&fixture).await?, (1, 1));
    fixture.close().await
}

#[tokio::test]
async fn an_uncertain_placement_is_repaired_as_before_whatever_its_machine() -> Result<()> {
    // Never confirmed started: released. Silent or not, so a healthy machine
    // and a silent one agree.
    for silent_for in [MINUTE / 2, 11 * MINUTE] {
        let (fixture, host) = machine_with_running_placement(silent_for).await?;
        sqlx::query("UPDATE workload_placements SET state='uncertain' WHERE id=?")
            .bind(PLACEMENT)
            .execute(&fixture.pool)
            .await?;
        assert_eq!(offered(&fixture, host).await?.as_deref(), Some("release"));
        assert_eq!(repair(&fixture, host).await?.len(), 1);
        assert_eq!(state(&fixture).await?, "failed");
        assert_eq!(held(&fixture).await?, (0, 0));
        let failure: String = sqlx::query_scalar(
            "SELECT detail_json FROM fleet_events WHERE placement_id=? AND kind='placement_failed'",
        )
        .bind(PLACEMENT)
        .fetch_one(&fixture.pool)
        .await?;
        assert!(
            serde_json::from_str::<Value>(&failure)?["message"]
                .as_str()
                .is_some_and(|message| message.contains("never confirmed")),
            "an uncertain release keeps its own message: {failure}"
        );
        fixture.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_lost_placement_that_is_not_running_is_not_offered() -> Result<()> {
    // Only `running` is lost with its machine. The others are settled by the
    // paths that exist for them, and not by this repair.
    for other in [
        "preparing",
        "registering",
        "starting",
        "stopping",
        "draining",
        "stopped",
    ] {
        let (fixture, host) = machine_with_running_placement(11 * MINUTE).await?;
        sqlx::query("UPDATE workload_placements SET state=? WHERE id=?")
            .bind(other)
            .bind(PLACEMENT)
            .execute(&fixture.pool)
            .await?;
        assert_eq!(offered(&fixture, host).await?, None, "{other}");
        assert!(repair(&fixture, host).await?.is_empty(), "{other}");
        assert_eq!(state(&fixture).await?, other);
        fixture.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_lost_placement_is_not_an_uncertain_one_for_fleet_health() -> Result<()> {
    // Fleet health says a machine "takes no new work while it has an
    // uncertain placement". A running placement lost with its machine is
    // offered for repair, but it blocks nothing new, so the live read still
    // names only the uncertain ones.
    let (fixture, host) = machine_with_running_placement(11 * MINUTE).await?;
    assert_eq!(listed(&fixture, host).await?.len(), 1);
    let mut connection = fixture.pool.acquire().await?;
    let blocking = super::super::unconfirmed::host_unconfirmed(&mut connection, &host.to_string())
        .await?;
    assert!(
        blocking.is_empty(),
        "fleet health's uncertain list is unchanged: {blocking:?}"
    );
    drop(connection);
    fixture.close().await
}

#[tokio::test]
async fn only_a_system_administrator_can_repair_a_lost_placement() -> Result<()> {
    let (fixture, host) = machine_with_running_placement(11 * MINUTE).await?;
    sqlx::query("UPDATE users SET role='member' WHERE id=?")
        .bind(ADMIN)
        .execute(&fixture.pool)
        .await?;
    assert!(matches!(
        fixture
            .service
            .repair_unconfirmed(&Fixture::principal(), host, &[placement_id()?])
            .await,
        Err(RegistryError::Forbidden | RegistryError::NotFound)
    ));
    assert_eq!(state(&fixture).await?, "running");
    assert_eq!(held(&fixture).await?, (1, 1));
    fixture.close().await
}
