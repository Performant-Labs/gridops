//! #342: GitHub deliveries are processed off the request path, and a periodic
//! sweep re-processes the ones left behind.
//!
//! One task owns automatic processing (A ruling 3), so at most one delivery
//! is processed at a time and no processing runs beside another. It takes
//! the delivery ids `receive` offers through a bounded channel, and runs
//! [`run_pass`] every [`SWEEP_EVERY`], the first time as soon as it starts.
//! `main` starts it with `AppState::start_webhook_processor`.
//!
//! A pass takes, oldest first, the signed deliveries still `received` past
//! [`SWEEP_GRACE_MILLIS`] (offered ids the channel could not hold, and ones a
//! stopped API never processed) and the `failed` ones whose next attempt is
//! due, until [`MAX_ATTEMPTS`]. Each is processed through
//! `super::process_stored`, the path `retry` uses, which marks it. After its
//! last attempt a delivery stays `failed` with its error, attempts and
//! payload. Each pass records itself in the
//! [`retention::WEBHOOK_SWEEP_MARKER_KEY`] setting, which the reconciler
//! waits for before it clears any processed payload (#343).
//!
//! The sweep runs here, not in the reconciler: processing needs this
//! process's clients (`AppState`), and the reconciler does not depend on the
//! API (A ruling 2).

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use gridops_core::{now_millis, retention};
use tokio::{
    sync::mpsc::{self, error::TrySendError},
    task::JoinHandle,
    time::MissedTickBehavior,
};

use super::{Processed, StoredDelivery, mark_delivery_failed, process_stored};
use crate::{error::ApiResult, state::AppState};

/// How long a `received` delivery is left to the background processor before
/// the sweep takes it, and before the overview counts it as waiting.
pub(crate) const SWEEP_GRACE_MILLIS: i64 = 60_000;
/// How often the sweep runs.
const SWEEP_EVERY: Duration = Duration::from_secs(30);
/// Attempts a delivery gets before the sweep gives up on it. With the
/// backoff of `mark_delivery_failed` (30 s doubling, at most an hour) the
/// last one comes about three hours after the first.
const MAX_ATTEMPTS: i64 = 10;
/// Deliveries one batch of a pass takes.
const BATCH_SIZE: i64 = 25;
/// Batches one pass runs at most, so a backlog never keeps the processor
/// from the ids `receive` offers for long.
const MAX_BATCHES: u32 = 4;
/// Ids the channel holds; `receive` never waits for room.
const QUEUE_CAPACITY: usize = 1_024;

/// The due deliveries, oldest first. The status index finds the few
/// `received` and `failed` rows, named because the planner could otherwise
/// walk the age index through every processed row.
const DUE_DELIVERIES: &str = r"SELECT id,event,action,signature_valid,payload
  FROM webhook_deliveries INDEXED BY webhook_deliveries_status_idx
  WHERE status IN ('received','failed') AND signature_valid=1 AND payload IS NOT NULL
    AND ((status='received' AND received_at<?)
      OR (status='failed' AND attempts<? AND (next_attempt_at IS NULL OR next_attempt_at<=?)))
  ORDER BY received_at LIMIT ?";

/// An offered delivery, if it is still `received`: the sweep may have taken
/// it while it waited in the channel.
const RECEIVED_DELIVERY: &str = r"SELECT id,event,action,signature_valid,payload
  FROM webhook_deliveries WHERE id=? AND status='received' AND signature_valid=1";

/// The channel between `receive` and the background processor. `AppState`
/// holds one; its receiving end goes to the first processor started.
#[derive(Clone)]
pub(crate) struct WebhookQueue {
    sender: mpsc::Sender<String>,
    receiver: Arc<Mutex<Option<mpsc::Receiver<String>>>>,
}

impl WebhookQueue {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::channel(QUEUE_CAPACITY);
        Self {
            sender,
            receiver: Arc::new(Mutex::new(Some(receiver))),
        }
    }

    /// Offers a recorded delivery to the background processor, without
    /// waiting. One the channel cannot hold stays `received`, and the sweep
    /// takes it after the grace.
    pub(super) fn offer(&self, delivery_id: String) {
        if let Err(TrySendError::Full(delivery_id)) = self.sender.try_send(delivery_id) {
            tracing::warn!(
                delivery_id,
                "webhook queue is full; the sweep will process the delivery"
            );
        }
    }

    /// Starts the one background processor over `state`: `None` when one
    /// was already started from this queue.
    pub(crate) fn start(&self, state: AppState) -> Option<JoinHandle<()>> {
        let receiver = self
            .receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        Some(tokio::spawn(run(state, receiver)))
    }
}

/// The background processor: offered deliveries as they come, and a sweep
/// pass on every tick, the first at once. One loop, so one at a time.
async fn run(state: AppState, mut receiver: mpsc::Receiver<String>) {
    let mut sweep = tokio::time::interval(SWEEP_EVERY);
    sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = sweep.tick() => {
                if let Err(error) = run_pass(&state).await {
                    tracing::warn!(error = ?error, "webhook sweep pass failed");
                }
            }
            Some(delivery_id) = receiver.recv() => {
                if let Err(error) = process_offered(&state, &delivery_id).await {
                    tracing::error!(
                        delivery_id,
                        error = ?error,
                        "could not process an offered webhook delivery; the sweep will"
                    );
                }
            }
        }
    }
}

/// Processes an offered delivery if it is still `received`.
async fn process_offered(state: &AppState, delivery_id: &str) -> ApiResult<()> {
    let Some(delivery) = sqlx::query_as::<_, StoredDelivery>(RECEIVED_DELIVERY)
        .bind(delivery_id)
        .fetch_optional(&state.database)
        .await?
    else {
        return Ok(());
    };
    if let Processed::Failed { error, .. } = process_stored(state, &delivery).await? {
        tracing::error!(
            delivery_id,
            event = delivery.event,
            error = ?error,
            "webhook processing failed; the sweep will retry it"
        );
    }
    Ok(())
}

/// What one sweep pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SweepReport {
    /// Deliveries processed.
    pub processed: u64,
    /// Deliveries that failed again and will be retried.
    pub failed: u64,
    /// Deliveries that failed their last attempt and stay `failed`.
    pub gave_up: u64,
}

/// One sweep pass: processes the due deliveries, oldest first, in batches,
/// then records the pass in [`retention::WEBHOOK_SWEEP_MARKER_KEY`]. Logs one
/// line when it did any work.
///
/// # Errors
///
/// A database error reading the due deliveries or writing the marker. A
/// delivery that fails to process is marked `failed` and counted, not
/// returned.
pub(super) async fn run_pass(state: &AppState) -> ApiResult<SweepReport> {
    let mut report = SweepReport::default();
    for _ in 0..MAX_BATCHES {
        let now = now_millis();
        let due = sqlx::query_as::<_, StoredDelivery>(DUE_DELIVERIES)
            .bind(now.saturating_sub(SWEEP_GRACE_MILLIS))
            .bind(MAX_ATTEMPTS)
            .bind(now)
            .bind(BATCH_SIZE)
            .fetch_all(&state.database)
            .await?;
        for delivery in &due {
            sweep_one(state, delivery, &mut report).await;
        }
        if i64::try_from(due.len()).unwrap_or(i64::MAX) < BATCH_SIZE {
            break;
        }
    }
    let now = now_millis();
    sqlx::query(
        r"INSERT INTO settings (key,value,updated_at) VALUES (?,?,?)
          ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
    )
    .bind(retention::WEBHOOK_SWEEP_MARKER_KEY)
    .bind(now.to_string())
    .bind(now)
    .execute(&state.database)
    .await?;
    if report != SweepReport::default() {
        tracing::info!(
            processed = report.processed,
            failed = report.failed,
            gave_up = report.gave_up,
            "webhook sweep processed leftover deliveries"
        );
    }
    Ok(report)
}

/// Processes one due delivery and counts the outcome. One that cannot be
/// processed at all (its stored payload is not a JSON object) is marked
/// `failed` too, so it uses up its attempts instead of coming back every
/// pass.
async fn sweep_one(state: &AppState, delivery: &StoredDelivery, report: &mut SweepReport) {
    let (error, attempts) = match process_stored(state, delivery).await {
        Ok(Processed::Processed) => {
            report.processed += 1;
            return;
        }
        Ok(Processed::Failed { error, attempts }) => (error, attempts),
        Err(error) => match mark_delivery_failed(&state.database, &delivery.id, &error).await {
            Ok(attempts) => (error, attempts),
            Err(mark) => {
                tracing::warn!(
                    delivery_id = delivery.id,
                    error = ?error,
                    mark_error = ?mark,
                    "could not mark a swept delivery failed"
                );
                report.failed += 1;
                return;
            }
        },
    };
    if attempts >= MAX_ATTEMPTS {
        report.gave_up += 1;
        tracing::warn!(
            delivery_id = delivery.id,
            event = delivery.event,
            attempts,
            error = ?error,
            "webhook delivery failed its last attempt; it stays failed"
        );
    } else {
        report.failed += 1;
        tracing::warn!(
            delivery_id = delivery.id,
            event = delivery.event,
            attempts,
            error = ?error,
            "webhook delivery failed; the sweep will retry it"
        );
    }
}
