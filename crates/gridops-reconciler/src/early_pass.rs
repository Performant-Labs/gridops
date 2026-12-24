//! Replacement runners soon after a place is freed, not at the next pass (#426).

use std::{future::Future, time::Duration};

use anyhow::Result;
use tokio::sync::Notify;

use super::Reconciler;

/// The least time between the end of a round and the next one.
pub(super) const ROUND_GAP: Duration = Duration::from_secs(3);

/// Who runs `reconcile_pool`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PassKind {
    /// The scheduled pass.
    Normal,
    /// An early round: it only starts runners.
    Early,
}

#[derive(Debug, Default)]
pub(super) struct EarlyPass {
    pub(super) wakes: Notify,
}

impl EarlyPass {
    pub(super) fn wake(&self) {}
}

/// Whether a job waits for a runner, in whatever pool.
pub(super) const A_JOB_WAITS: &str = "SELECT 0";

/// Runs `round` for the wakes that come.
pub(super) async fn bundled<F, Fut>(_early: &EarlyPass, _round: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<()>>,
{
}

/// One early round.
pub(super) async fn round(_app: &Reconciler) -> Result<()> {
    Ok(())
}
