//! What the manager last learned of the Tart agent's health.
//!
//! The manager's own health must answer inside the two seconds compose gives
//! it, but the agent's health runs `tart --version`, `tart list`, `df` and
//! `ps` on the Mac and crosses the tailnet, so it routinely takes longer than
//! one second (1–6 s from the control-plane host, and much longer while the Mac is busy). Asking
//! the agent afresh with a one-second limit on every check therefore reported
//! a healthy agent as unavailable on nearly every check.
//!
//! Instead each check starts a refresh, unless one is already running, gives
//! it up to the health limit, and then answers from the latest finished
//! refresh. A refresh has a limit of its own, long enough for a busy Mac and
//! short enough that a Mac asleep with the connection open is reported
//! unavailable within it. An answer older than `MAX_AGE` is not trusted.

use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::{
    sync::watch,
    time::{Duration, Instant},
};

/// How long one refresh may wait for the agent's health. A Mac asleep with
/// the connection open is reported unavailable once this has passed.
pub(crate) const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);

/// How old the last good answer may be and still count. Longer than
/// `REFRESH_TIMEOUT`, so a refresh still running on a slow Mac does not
/// make a good answer from the one before it expire.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(90);

/// The result of the latest refresh that finished.
#[derive(Clone, Debug)]
pub(crate) struct Observation {
    pub(crate) at: Instant,
    /// The agent's health, or `None` when it could not be had.
    pub(crate) health: Option<Value>,
}

/// What a health check reports for the agent.
#[derive(Debug, PartialEq)]
pub(crate) enum Report {
    /// The agent answered `health`. `stale` when that answer is from an
    /// earlier refresh, because the one this check started has not finished.
    Available { health: Value, stale: bool },
    /// The latest refresh failed, none has finished yet, or the last good
    /// answer is older than `MAX_AGE`.
    Unavailable,
}

pub(crate) struct TartHealthCache {
    state: Mutex<CacheState>,
    /// Bumped each time a refresh finishes.
    finished: watch::Sender<u64>,
}

#[derive(Default)]
struct CacheState {
    last: Option<Observation>,
    refreshing: bool,
}

impl Default for TartHealthCache {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            finished: watch::channel(0).0,
        }
    }
}

impl TartHealthCache {
    /// Starts `fetch` as the refresh unless one is already running, waits up
    /// to `wait` for the running refresh to finish, and reports from the
    /// latest finished one.
    pub(crate) async fn check<F>(self: &Arc<Self>, wait: Duration, fetch: F) -> Report
    where
        F: Future<Output = Option<Value>> + Send + 'static,
    {
        let mut finished = self.finished.subscribe();
        let start = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            !std::mem::replace(&mut state.refreshing, true)
        };
        if start {
            let cache = Arc::clone(self);
            tokio::spawn(async move {
                let health = fetch.await;
                cache.record(health);
            });
        }
        let fresh = tokio::time::timeout(wait, finished.changed()).await.is_ok();
        self.report(fresh)
    }

    fn record(&self, health: Option<Value>) {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.last = Some(Observation {
                at: Instant::now(),
                health,
            });
            state.refreshing = false;
        }
        self.finished
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    fn report(&self, fresh: bool) -> Report {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        match &state.last {
            Some(Observation {
                at,
                health: Some(health),
            }) if at.elapsed() <= MAX_AGE => Report::Available {
                health: health.clone(),
                stale: !fresh,
            },
            _ => Report::Unavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    const WAIT: Duration = Duration::from_secs(1);

    async fn answer_after(delay: Duration, health: Option<Value>) -> Option<Value> {
        tokio::time::sleep(delay).await;
        health
    }

    /// The fault behind the dashboard's "Tart agent is unreachable" (2026-12):
    /// an agent that always takes longer than the health limit to answer was
    /// reported unavailable on every check. Its last answer must be used.
    #[tokio::test(start_paused = true)]
    async fn an_agent_slower_than_the_health_limit_is_reported_available() {
        let cache = Arc::new(TartHealthCache::default());
        let slow = Duration::from_secs(3);
        // Nothing has answered yet: nothing to vouch for the agent.
        assert_eq!(
            cache
                .check(WAIT, answer_after(slow, Some(json!({ "status": "ok" }))))
                .await,
            Report::Unavailable
        );
        tokio::time::sleep(slow).await;
        // Every later check is answered from the refresh before it.
        for _ in 0..5 {
            let report = cache
                .check(WAIT, answer_after(slow, Some(json!({ "status": "ok" }))))
                .await;
            assert_eq!(
                report,
                Report::Available {
                    health: json!({ "status": "ok" }),
                    stale: true
                }
            );
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_answers_in_time_is_current() {
        let cache = Arc::new(TartHealthCache::default());
        let report = cache
            .check(
                WAIT,
                answer_after(Duration::from_millis(200), Some(json!({ "status": "ok" }))),
            )
            .await;
        assert_eq!(
            report,
            Report::Available {
                health: json!({ "status": "ok" }),
                stale: false
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_refresh_makes_the_agent_unavailable_at_once() {
        let cache = Arc::new(TartHealthCache::default());
        cache
            .check(WAIT, answer_after(Duration::ZERO, Some(json!({}))))
            .await;
        assert_eq!(
            cache.check(WAIT, answer_after(Duration::ZERO, None)).await,
            Report::Unavailable
        );
    }

    /// A Mac that stops answering without failing (asleep with the
    /// connection open) is not vouched for by its last answer for ever.
    #[tokio::test(start_paused = true)]
    async fn an_old_answer_expires_while_a_refresh_hangs() {
        let cache = Arc::new(TartHealthCache::default());
        cache
            .check(WAIT, answer_after(Duration::ZERO, Some(json!({}))))
            .await;
        let hang = || answer_after(Duration::from_hours(24), Some(json!({})));
        assert!(matches!(
            cache.check(WAIT, hang()).await,
            Report::Available { stale: true, .. }
        ));
        tokio::time::sleep(MAX_AGE).await;
        assert_eq!(cache.check(WAIT, hang()).await, Report::Unavailable);
    }

    /// Checks arriving while a refresh runs wait for that refresh instead of
    /// each sending the slow Mac another request.
    #[tokio::test(start_paused = true)]
    async fn one_refresh_at_a_time() {
        let cache = Arc::new(TartHealthCache::default());
        let started = Arc::new(AtomicUsize::new(0));
        let fetch = || {
            let started = Arc::clone(&started);
            async move {
                started.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(5)).await;
                Some(json!({}))
            }
        };
        for _ in 0..4 {
            cache.check(WAIT, fetch()).await;
        }
        assert_eq!(started.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_secs(5)).await;
        cache.check(WAIT, fetch()).await;
        assert_eq!(started.load(Ordering::SeqCst), 2);
    }
}
