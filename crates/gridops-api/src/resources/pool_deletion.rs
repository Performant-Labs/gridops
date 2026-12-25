//! Deleting a runner pool in the background (#402).
//!
//! A pool's history can take longer to delete than a request may last, so a
//! task of this process does it and outlives the request that asked. The task
//! is not remembered anywhere else: when the API stops, the pool stays
//! `deleting` with what was already deleted gone, and only a new delete
//! request goes on with it.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
};

use gridops_core::fleet::targets::{self, PoolDeletion};

use super::*;

/// How long a delete request waits for its pool to be gone before it answers
/// that the deletion goes on. It ends before the API's 30 second request limit.
const ANSWER_AFTER: Duration = Duration::from_secs(20);

/// The pools a task of this process is deleting.
#[derive(Clone, Default)]
pub(crate) struct PoolDeletions(Arc<Mutex<HashSet<String>>>);

impl PoolDeletions {
    /// Claims the deletion of a pool until the claim is dropped; `None` while
    /// another task has it.
    fn claim(&self, pool_id: &str) -> Option<Claim> {
        self.pools().insert(pool_id.to_owned()).then(|| Claim {
            deletions: self.clone(),
            pool_id: pool_id.to_owned(),
        })
    }

    fn pools(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Claim {
    deletions: PoolDeletions,
    pool_id: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.deletions.pools().remove(&self.pool_id);
    }
}

/// Answers `200` once the pool is gone, and `202` with `deleting: true` when
/// it takes longer than [`ANSWER_AFTER`] or an earlier request's deletion of
/// the pool is still running.
pub async fn delete_runner_pool(
    State(state): State<AppState>,
    Path(pool_id): Path<String>,
    PoolWriteUser(user, ..): PoolWriteUser<PoolsManage>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    pool_access(&state, &user, &pool_id).await?;
    assert_pool_admin(&state, &user, &pool_id).await?;
    let still_deleting = || {
        (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "deleting": true })),
        )
    };
    let Some(claim) = state.pool_deletions.claim(&pool_id) else {
        return Ok(still_deleting());
    };
    let deletion = tokio::spawn(async move {
        let _claim = claim;
        let deleted = delete_pool(&state, &user, &pool_id).await;
        // The request that asked may be gone, and its answer with it.
        if let Err(error) = &deleted {
            tracing::warn!(pool_id, error = ?error, "runner pool was not deleted");
        }
        deleted
    });
    match tokio::time::timeout(ANSWER_AFTER, deletion).await {
        Ok(deleted) => {
            deleted.map_err(|error| ApiError::Internal(error.into()))??;
            Ok((StatusCode::OK, Json(json!({ "ok": true }))))
        }
        Err(_) => Ok(still_deleting()),
    }
}

async fn delete_pool(state: &AppState, user: &AuthUser, pool_id: &str) -> ApiResult<()> {
    match targets::mark_pool_deleting(&state.database, pool_id)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?
    {
        PoolDeletion::Marked => {}
        PoolDeletion::StillRunning => {
            // A pool in `deleting` can't be scaled, so it gets other advice.
            let deleting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=? AND state='deleting')",
            )
            .bind(pool_id)
            .fetch_one(&state.database)
            .await
            .map_err(|error| ApiError::Internal(error.into()))?;
            return Err(if deleting {
                still_running_while_deleting()
            } else {
                ApiError::Conflict(
                    "This pool still has runners on fleet machines. Scale it to zero or pause it, wait for them to stop, then delete it. While GitHub gives no answer, only pausing it ends them, after 10 minutes at most."
                        .into(),
                )
            });
        }
        PoolDeletion::Gone => {
            return Err(ApiError::NotFound("Runner pool does not exist.".into()));
        }
    }
    let runners = runners_for_pool(state, pool_id).await?;
    for runner in &runners {
        delete_runner_resources(state, user, runner, Removal::Ordered).await?;
    }
    // What a pass would still do for its runners on machines, with their rows (#412).
    gridops_core::provisioning::look_again_for_registrations_of_pool(&state.database, pool_id)
        .await?;
    if !targets::delete_pool(&state.database, pool_id)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?
    {
        return Err(still_running_while_deleting());
    }
    audit(
        state,
        user,
        "runner_pool.deleted",
        "runner_pool",
        Some(pool_id),
        json!({ "runners": runners.len() }),
    )
    .await
}

/// The refusal for a pool already in `deleting`: what was deleted stays
/// deleted, and the same request goes on once the workload has ended.
fn still_running_while_deleting() -> ApiError {
    ApiError::Conflict(
        "A workload is still running on this pool, which is being deleted. Send the same delete again once it has ended; the deletion goes on from where it stopped."
            .into(),
    )
}
