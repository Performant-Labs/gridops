//! Replacement runners soon after a place is freed, not at the next pass (#426).
//!
//! The end worker finishes a cleaned runner within seconds and places the
//! requests that already wait (#410). Where none waits the replacement has still
//! to be asked for, and only the pool loop of a pass does that, up to 30 s later.
//! So the end worker wakes an *early round*: that same loop over all pools, in the
//! same order and by the same rules (`reconcile_pool`), without what a round has no
//! ground for:
//!
//! - It removes no runner that a machine has taken, and asks GitHub nothing. What it
//!   finds missing is started; what is too much is the pass's. A start request that
//!   waits behind an earlier run is withdrawn, as in a pass: that is the order.
//! - It has no list of the runner manager's, so it takes only pools that run on
//!   fleet machines alone.
//! - It leaves the probe of an open circuit to the pass.
//!
//! All pools, since a pool earlier in the order may have an older job for the place
//! that was freed. One that the round has to leave out, but that a pass would give
//! runners to, keeps its machines from the pools behind it.
//!
//! The pool loop of a pass and a round never overlap ([`EarlyPass::gate`]): each
//! reads what is there after the other has ended. A lost wake costs time only.

use std::{
    collections::HashSet,
    future::Future,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::Result;
use gridops_core::{assigned_queued_jobs, fleet::targets, now_millis};
use tokio::sync::{Mutex, MutexGuard, Notify};

use super::{
    ManagerView, Pool, Reconciler, active_plain_runners, fleet, load_pool, load_pools,
    reconcile_pool, setting_bool, starts_on_the_host,
};

/// The least time between the end of a round and the next one, so that a burst of
/// endings makes a few rounds and not one for each.
pub(super) const ROUND_GAP: Duration = Duration::from_secs(3);

/// Whether `reconcile_pool` runs in the scheduled pass or in an early round.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PassKind {
    Normal,
    /// Starts runners, and removes none.
    Early,
}

/// What wakes the early rounds, and what keeps them apart from the passes.
#[derive(Debug, Default)]
pub(super) struct EarlyPass {
    pub(super) wakes: Notify,
    /// The pool being reconciled withdrew start requests that it has to make again.
    again: AtomicBool,
    gate: Mutex<()>,
}

impl EarlyPass {
    /// A place was freed. Many wakes before the next round are one.
    pub(super) fn wake(&self) {
        self.wakes.notify_one();
    }

    /// The pool being reconciled is to be gone over once more, see
    /// [`reconcile_and_ask_again`].
    pub(super) fn ask_again(&self) {
        self.again.store(true, Ordering::Relaxed);
    }

    /// Whether requests were withdrawn, so that the pool is gone over once more.
    pub(super) fn asks_again(&self) -> bool {
        self.again.load(Ordering::Relaxed)
    }

    /// Held by the pool loop of a pass, and by a round, from before it reads the
    /// pools to its end.
    pub(super) async fn gate(&self) -> MutexGuard<'_, ()> {
        self.gate.lock().await
    }
}

/// Runs the early rounds. `main` spawns it beside the end worker.
pub(super) async fn worker(app: Reconciler) {
    bundled(&app.early, || round(&app)).await;
}

/// Runs `round` once for the wakes that came since the last one began, and lets
/// [`ROUND_GAP`] pass after each. One that fails is not tried again: the next wake
/// or the pass does its work.
pub(super) async fn bundled<F, Fut>(early: &EarlyPass, mut round: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<()>>,
{
    loop {
        early.wakes.notified().await;
        if let Err(error) = round().await {
            tracing::warn!(error = ?error, "an early round failed; the next pass does its work");
        }
        tokio::time::sleep(ROUND_GAP).await;
    }
}

/// Whether a job waits for a runner, in whatever pool. The first condition on each
/// table and the order are those of its partial index of open jobs: else `SQLite`
/// reads every job there ever was.
pub(super) const A_JOB_WAITS: &str =
    "SELECT (SELECT 1 FROM workflow_jobs WHERE status<>'completed' AND status='queued'
              ORDER BY created_at LIMIT 1) IS NOT NULL
         OR (SELECT 1 FROM gitlab_jobs
              WHERE status IN ('created','waiting_for_resource','preparing','pending','running') AND status='pending'
              ORDER BY created_at LIMIT 1) IS NOT NULL";

/// Whether a pass could start a runner for the pool: not while each of its places is
/// held by a runner that has a job or is on its way up. One whose request still waits
/// for a machine holds none: a run may get its place. The index is named, since the
/// planner may else read every runner the pool ever had. Binds the pool.
pub(super) const MAY_GET_A_RUNNER: &str = concat!(
    "SELECT pool.max_count>(SELECT COUNT(*) FROM runners held INDEXED BY runners_pool_status_idx
              WHERE held.pool_id=pool.id AND ",
    gridops_core::runner_in_service!("held"),
    " AND (held.busy=1 OR (held.status='starting' AND NOT EXISTS (
              SELECT 1 FROM workload_intents request
               WHERE request.workload_id=held.id AND request.status='queued'))))
       FROM runner_pools pool WHERE pool.id=?"
);

async fn may_get_a_runner(app: &Reconciler, pool: &Pool) -> Result<bool> {
    Ok(sqlx::query_scalar(MAY_GET_A_RUNNER)
        .bind(&pool.id)
        .fetch_optional(&app.database)
        .await?
        .unwrap_or(false))
}

/// One early round: every pool in the order of a pass. A pool that fails is logged
/// and left to the pass, which records it if it fails there too.
pub(super) async fn round(app: &Reconciler) -> Result<()> {
    let _gate = app.early.gate().await;
    if setting_bool(&app.database, "provisioningPaused", false).await {
        return Ok(());
    }
    let builtin_enabled = gridops_core::builtin_host::is_enabled(&app.database).await;
    let a_job_waits: bool = sqlx::query_scalar(A_JOB_WAITS)
        .fetch_one(&app.database)
        .await?;
    gridops_core::fleet::limits::refresh_after_a_change(&app.database).await;
    let mut kept = HashSet::new();
    for pool in load_pools(&app.database).await? {
        if let Err(error) = visit(app, &pool, builtin_enabled, a_job_waits, &mut kept).await {
            tracing::warn!(pool_id = %pool.id, pool = %pool.name, error = ?error, "an early round failed for a pool; the next pass does its work");
        }
    }
    // A pass may have begun meanwhile: what this read is older than its own steps.
    app.demands.begin_pass().await;
    Ok(())
}

/// Reconciles `pool` if a round may. `kept` are the machines that pools before it,
/// left out of this round, would be given a place on by a pass.
async fn visit(
    app: &Reconciler,
    pool: &Pool,
    builtin_enabled: bool,
    a_job_waits: bool,
    kept: &mut HashSet<String>,
) -> Result<()> {
    if pool.paused || pool.retry_deferred(now_millis()) {
        return Ok(());
    }
    let desired = pool.desired_count.clamp(pool.min_count, pool.max_count);
    let short = active_plain_runners(&app.database, &pool.id).await? < desired;
    let for_a_job = pool.autoscaling_enabled && a_job_waits;
    if !(short || for_a_job) {
        return Ok(());
    }
    let profiles = fleet::profiles(app, &pool.id).await?;
    let left_out = pool.provision_circuit_open
        || profiles.is_empty()
        || starts_on_the_host(app, pool, builtin_enabled).await?;
    if left_out || !kept.is_empty() {
        let mut machines = Vec::new();
        for profile in &profiles {
            machines.extend(targets::platform_machines(&app.database, profile).await?.0);
        }
        if left_out || machines.iter().any(|machine| kept.contains(machine)) {
            if short
                || (may_get_a_runner(app, pool).await?
                    && assigned_queued_jobs(&app.database, &pool.id).await? > 0)
            {
                kept.extend(machines);
            }
            return Ok(());
        }
    }
    let view = ManagerView::default();
    reconcile_and_ask_again(app, pool, &view, false, builtin_enabled, PassKind::Early).await
}

/// [`reconcile_pool`], and if it withdrew the requests of later runs for an earlier one in a
/// pool that is first on shared machines, once more by the rules of a round: it read what
/// the pool needs before that, and the places that come free until the next pass would go
/// to other pools (#472). Under the gate, so one pool at a time. If the first go fails, the
/// next pass or round makes them.
pub(super) async fn reconcile_and_ask_again(
    app: &Reconciler,
    pool: &Pool,
    view: &ManagerView,
    provisioning_paused: bool,
    builtin_enabled: bool,
    kind: PassKind,
) -> Result<()> {
    app.early.again.store(false, Ordering::Relaxed);
    // Boxed, since it is by far the largest part of a pass's future.
    Box::pin(reconcile_pool(
        app,
        pool,
        view,
        provisioning_paused,
        builtin_enabled,
        kind,
    ))
    .await?;
    if !app.early.again.swap(false, Ordering::Relaxed) {
        return Ok(());
    }
    app.demands.forget(&pool.id).await;
    let Some(pool) = load_pool(&app.database, &pool.id).await? else {
        return Ok(());
    };
    if pool.paused || pool.provision_circuit_open || pool.retry_deferred(now_millis()) {
        return Ok(());
    }
    Box::pin(reconcile_pool(
        app,
        &pool,
        view,
        provisioning_paused,
        builtin_enabled,
        PassKind::Early,
    ))
    .await
}
