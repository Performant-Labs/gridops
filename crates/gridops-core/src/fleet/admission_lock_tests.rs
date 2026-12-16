//! A slice over work no machine can take holds no write lock (#395).
//!
//! When the only machine a pool's work can run on goes offline, that work
//! stays queued pass after pass. Before #395 each slice took `BEGIN IMMEDIATE`
//! for every such intent just to record the reason it already had, so the
//! backlog held the write lock for most of each pass and other writers timed
//! out (`busy_timeout`, code 5).

use std::time::Instant;

use super::*;

const INTENTS: usize = 24;

#[tokio::test]
async fn a_slice_over_work_no_machine_can_take_needs_no_write_lock() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=? WHERE id=?")
        .bind(now_millis() - 600_000)
        .bind(HOST)
        .execute(&database.pool)
        .await?;
    let service = FleetService::new(database.pool.clone());
    for n in 0..INTENTS {
        service
            .submit_intent(
                &principal(),
                request(
                    &format!("offline-{n}"),
                    &format!("52000000-0000-4000-8000-{:012}", 900 + n),
                )?,
            )
            .await?;
    }

    // The first slice records why each intent waits: that is a write.
    let first = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(100)?)
        .await?;
    assert_eq!((first.admitted, first.queued), (0, INTENTS));
    let recorded = reasons(&database.pool).await?;
    assert_eq!(recorded.len(), INTENTS);
    assert!(
        recorded.iter().all(|(_, reason, _)| reason.is_some()),
        "every waiting intent carries its reason: {recorded:?}"
    );

    // Another writer holds the write lock across the whole next slice. The
    // slice has nothing new to write, so it finishes without waiting for it;
    // the old slice waited the full 5 s `busy_timeout` on its first intent.
    let other = database.open_pool().await?;
    let held = other.begin_with("BEGIN IMMEDIATE").await?;
    let started = Instant::now();
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        service.run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(100)?),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the slice waited for the write lock another writer holds"))??;
    let took = started.elapsed();
    held.rollback().await?;
    assert_eq!((second.admitted, second.queued), (0, INTENTS));
    assert!(took < Duration::from_secs(2), "slice took {took:?}");
    assert_eq!(
        reasons(&database.pool).await?,
        recorded,
        "an unchanged reason is not written again, so updated_at stays"
    );

    // The machine comes back: the read finds a place, and the write pass
    // admits the work as before.
    let now = now_millis();
    sqlx::query(
        "UPDATE fleet_hosts SET last_heartbeat_at=?,last_inventory_at=?,authority_expires_at=?
          WHERE id=?",
    )
    .bind(now)
    .bind(now)
    .bind(now + 90_000)
    .bind(HOST)
    .execute(&database.pool)
    .await?;
    let third = service
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(100)?)
        .await?;
    assert!(
        third.admitted > 0,
        "admitted none after the machine came back: {third:?}"
    );
    other.close().await;
    database.close().await
}

/// The id, reason and `updated_at` of each intent this test queued, by id.
async fn reasons(pool: &SqlitePool) -> Result<Vec<(String, Option<String>, i64)>> {
    Ok(sqlx::query_as(
        "SELECT id,reason_code,updated_at FROM workload_intents
          WHERE status='queued' AND workload_id LIKE '52000000-0000-4000-8000-%' ORDER BY id",
    )
    .fetch_all(pool)
    .await?)
}
