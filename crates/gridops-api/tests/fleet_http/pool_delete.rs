//! `DELETE /api/v1/runner-pools/{pool_id}` for a pool with a long fleet
//! history (#402): asked twice at once, asked by a client that goes away, and
//! what else may be asked of a pool while it is being deleted. How the rows
//! go is in `gridops-core`'s `pool_delete` tests.
//!
//! These hold whether the API answers once the pool is gone or before that:
//! they wait for the pool to go.

use super::{placement::eventually, *};

#[path = "../../../gridops-core/tests/support/pool_history.rs"]
#[allow(dead_code)] // The live workload is for `gridops-core`'s own tests.
mod pool_history;
use pool_history::{History, pool_rows, seed_host, seed_pool};

const POOL: &str = "doomed";

/// Long enough to take many batches.
const LONG: History = History {
    placements: 1_500,
    pool_events: 3_000,
    first_placement_events: 0,
};

/// A pool with a long history that is already `deleting`, as an earlier
/// version could leave one, and that the fixture's user may administer.
async fn seed_deleting_pool(f: &Fixture) -> Result<()> {
    seed_host(&f.database).await?;
    sqlx::query(
        "INSERT INTO user_installations (user_id,installation_id,permission,created_at)
         VALUES ('fleet-user',42,'admin',1)",
    )
    .execute(&f.database)
    .await?;
    seed_pool(&f.database, POOL, LONG, true).await
}

fn delete(f: &Fixture) -> reqwest::RequestBuilder {
    f.client
        .delete(format!("{}/api/v1/runner-pools/{POOL}", f.origin))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
}

async fn total_rows(f: &Fixture) -> Result<i64> {
    Ok(pool_rows(&f.database, POOL)
        .await?
        .iter()
        .map(|(_, rows)| rows)
        .sum())
}

async fn pool_exists(f: &Fixture) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=?)")
            .bind(POOL)
            .fetch_one(&f.database)
            .await?,
    )
}

/// How many times the pool's deletion was audited, once it has been.
async fn audited_deletions(f: &Fixture) -> Result<i64> {
    eventually("the deletion's audit event", || async {
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_events WHERE action='runner_pool.deleted' AND target_id=?",
        )
        .bind(POOL)
        .fetch_one(&f.database)
        .await?;
        Ok((audited > 0).then_some(audited))
    })
    .await
}

/// A pool left `deleting` stays as it is when a new version starts: deleting
/// it takes a new request. Two such requests at once both end without a
/// server error, and the pool is deleted, and audited, once.
#[tokio::test]
async fn two_delete_requests_at_once_delete_a_pool_left_deleting_once() -> Result<()> {
    let mut f = Fixture::new().await?;
    f.stop()?;
    seed_deleting_pool(&f).await?;
    let before = pool_rows(&f.database, POOL).await?;
    f.start_again().await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        pool_rows(&f.database, POOL).await?,
        before,
        "starting the API must not start deleting a pool"
    );

    let (one, two) = tokio::join!(delete(&f).send(), delete(&f).send());
    let statuses = [one?.status(), two?.status()];
    assert!(
        statuses.iter().any(StatusCode::is_success)
            && !statuses.iter().any(StatusCode::is_server_error),
        "the two requests were answered {statuses:?}"
    );
    eventually("the pool to be deleted", || async {
        Ok((!pool_exists(&f).await?).then_some(()))
    })
    .await?;
    assert_eq!(total_rows(&f).await?, 0, "history left without its pool");
    assert_eq!(
        audited_deletions(&f).await?,
        1,
        "the second request ({statuses:?}) did the deletion again"
    );
    Ok(())
}

/// A client that goes away while its pool is being deleted loses nothing:
/// what was deleted stays deleted, and another request ends with the pool
/// gone, never refused for good because the first one was cut off.
#[tokio::test]
async fn a_delete_whose_client_goes_away_can_be_asked_for_again() -> Result<()> {
    let f = Fixture::new().await?;
    seed_deleting_pool(&f).await?;
    let before = total_rows(&f).await?;

    let request = tokio::spawn(delete(&f).send());
    eventually("part of the history to be deleted", || async {
        // The pool still being there after the count makes the count a part.
        let rows = total_rows(&f).await?;
        if !pool_exists(&f).await? {
            bail!("the pool and its {before} rows were deleted in one step, so a cut-off request keeps no progress");
        }
        Ok((rows < before).then_some(()))
    })
    .await?;
    request.abort();

    eventually("a new request to finish the deletion", || async {
        let status = delete(&f).send().await?.status();
        if status.is_server_error() {
            bail!("the new request was answered {status}");
        }
        Ok((!pool_exists(&f).await?).then_some(()))
    })
    .await?;
    assert_eq!(total_rows(&f).await?, 0, "history left without its pool");
    assert_eq!(audited_deletions(&f).await?, 1);
    Ok(())
}

/// Nothing starts work for a pool that is being deleted, so no action takes
/// it out of `deleting` or unpauses it: each is refused as a conflict.
#[tokio::test]
async fn a_pool_being_deleted_cannot_be_put_back_to_work() -> Result<()> {
    let f = Fixture::new().await?;
    seed_deleting_pool(&f).await?;
    let mut answers = Vec::new();
    for action in ["pause", "resume", "retry", "scale", "reconcile"] {
        let status = f
            .client
            .post(format!("{}/api/v1/runner-pools/{POOL}/action", f.origin))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&json!({"action": action, "desiredCount": 1}))
            .send()
            .await?
            .status();
        let (state, paused): (String, bool) =
            sqlx::query_as("SELECT state,paused FROM runner_pools WHERE id=?")
                .bind(POOL)
                .fetch_one(&f.database)
                .await?;
        answers.push((action, status.as_u16(), state, paused));
        // Each action is judged on its own.
        sqlx::query("UPDATE runner_pools SET state='deleting',paused=1 WHERE id=?")
            .bind(POOL)
            .execute(&f.database)
            .await?;
    }
    let refused = |action| (action, 409, "deleting".to_owned(), true);
    assert_eq!(
        answers,
        [
            refused("pause"),
            refused("resume"),
            refused("retry"),
            refused("scale"),
            refused("reconcile"),
        ],
        "(action, answer, the pool's state after it, paused)"
    );
    Ok(())
}
