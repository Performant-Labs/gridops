//! Whether a machine is fit to take new runners, judged by how its recent
//! starts went.
//!
//! A machine whose network drops packets, or whose agent keeps losing its
//! session, fails a share of the runner starts placed on it while it still
//! looks healthy. Each failure is recorded as a `placement_failed` event (see
//! [`super::failure`]). When a machine fails [`START_GATE_FAILURES`] starts
//! within [`START_GATE_WINDOW_MILLIS`], with no successful start after them,
//! admission stops choosing it for new placements until the failures age out
//! of the window (the cool-down), one of its starts succeeds, or an operator
//! lifts the gate ([`START_GATE_LIFTED_EVENT`], #397).
//!
//! The gate only skips the machine when choosing where a new runner goes. It
//! never changes the machine's lifecycle, never drains or retires it, and
//! never touches what already runs there.

use serde_json::Value;
use sqlx::{Row as _, Sqlite, Transaction};

use super::{
    failure::{PLACEMENT_FAILED_EVENT, PlacementFailureReason},
    server_restart::SERVER_RESTARTED,
};

/// Start failures, with no successful start after them, that take a machine
/// out of placement. Three keeps a machine that loses one start in five or
/// ten to packet loss in use (a success in between resets the count), while
/// one that fails every start is set aside after three runners.
pub const START_GATE_FAILURES: usize = 3;

/// How far back start failures count. It is also the longest cool-down: a
/// gated machine is reconsidered once its third most recent failure is this
/// old. Fifteen minutes is several start attempts' worth (a start has a 30 s
/// command deadline and a 60 s registration window) without parking a machine
/// for long after a passing network fault.
pub const START_GATE_WINDOW_MILLIS: i64 = 15 * 60_000;

/// Agent failure codes that describe the request rather than the machine: a
/// cancelled command, an invalid configuration or an unsupported request
/// would fail the same way anywhere, so they don't count against a machine.
const NOT_THE_MACHINES_FAULT: [&str; 3] = ["cancelled", "configuration", "unsupported"];

/// The agent's failure code (`FailureCode::ControlPlane`) for a start that
/// `GridOps`'s own API failed: the agent could not fetch the start's
/// registration material because the API answered 5xx, timed out or could
/// not be reached (#339). It is not the machine's fault, so it never counts
/// here; unlike the codes above, a retry can succeed, so the start is retried
/// ([`is_retryable_start_failure`]).
const CONTROL_PLANE: &str = "control_plane";

/// The kind of the event (and the action of the audit entry) an operator's
/// lift of a machine's start gate is recorded as (#397). The gate treats the
/// latest lift like a successful start: only failures after it count, so the
/// gate lifts at once, and three new failures set the machine aside again.
pub const START_GATE_LIFTED_EVENT: &str = "fleet.host.start_gate_lifted";

/// Whether a recorded failure says a start failed on the machine, as opposed
/// to an administrator or the pool withdrawing it, `GridOps`'s own API failing
/// it, or no cause being known. `agent_code` is the agent's own failure code,
/// when it reported one.
///
/// The other causes counted here are recorded with nothing that tells the
/// server's fault from the machine's (the server records none of its own 5xx
/// answers), so they keep counting (#339).
#[must_use]
pub fn is_start_failure(reason: PlacementFailureReason, agent_code: Option<&str>) -> bool {
    match reason {
        PlacementFailureReason::AgentReported => !agent_code
            .is_some_and(|code| NOT_THE_MACHINES_FAULT.contains(&code) || code == CONTROL_PLANE),
        PlacementFailureReason::AgentOutcomeUnknown
        | PlacementFailureReason::PrepareDeadlineExpired
        | PlacementFailureReason::StartDeadlineExpired
        | PlacementFailureReason::AgentSessionLost
        | PlacementFailureReason::HostEpochChanged => true,
        PlacementFailureReason::RunnerRemovedBeforeStart
        | PlacementFailureReason::OperatorReleased
        | PlacementFailureReason::RegistrationTimedOut
        | PlacementFailureReason::Unknown => false,
    }
}

/// The reason of a recorded `placement_failed` event, when it counts as the
/// machine's start failure: [`is_start_failure`], and no restart of `GridOps`
/// caused it (#493). The start gate, fleet health and the machine rollup all
/// judge the events by this.
#[must_use]
pub fn counted_failure(detail: &Value) -> Option<PlacementFailureReason> {
    let text = |key| detail.get(key).and_then(Value::as_str);
    let reason = PlacementFailureReason::from_code(text("reason").unwrap_or(""));
    (is_start_failure(reason, text("agent_code"))
        && detail.get(SERVER_RESTARTED) != Some(&Value::Bool(true)))
    .then_some(reason)
}

/// Whether a failed start is worth starting again: a start failure on the
/// machine ([`is_start_failure`]), or one `GridOps`'s own API caused, which a
/// later attempt can get past and which the start gate never counts (#339).
#[must_use]
pub fn is_retryable_start_failure(
    reason: PlacementFailureReason,
    agent_code: Option<&str>,
) -> bool {
    is_start_failure(reason, agent_code)
        || (reason == PlacementFailureReason::AgentReported && agent_code == Some(CONTROL_PLANE))
}

/// A machine set aside from new placements, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartGate {
    /// Start failures in the window since the last successful start or lift.
    pub failures: usize,
    /// The oldest of them.
    pub since: i64,
    /// When the machine is reconsidered if nothing else changes: the moment
    /// fewer than [`START_GATE_FAILURES`] failures remain in the window.
    pub until: i64,
}

impl StartGate {
    /// The window in whole minutes, for messages.
    #[must_use]
    pub const fn window_minutes() -> i64 {
        START_GATE_WINDOW_MILLIS / 60_000
    }

    /// What an operator reads on the machine.
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "Not accepting new runners: {} start failures in the last {} minutes.",
            self.failures,
            Self::window_minutes()
        )
    }
}

/// The gate for a machine whose start failures happened at `failures`
/// (milliseconds, any order) and whose latest reset, if any, was at
/// `last_success`: a successful start, or an operator's lift of the gate,
/// whichever came later. `None` means the machine takes new runners.
#[must_use]
pub fn evaluate(failures: &[i64], last_success: Option<i64>, now: i64) -> Option<StartGate> {
    let floor = (now - START_GATE_WINDOW_MILLIS).max(last_success.map_or(i64::MIN, |at| at + 1));
    let mut counted: Vec<i64> = failures
        .iter()
        .copied()
        .filter(|at| *at >= floor && *at <= now)
        .collect();
    if counted.len() < START_GATE_FAILURES {
        return None;
    }
    counted.sort_unstable_by(|a, b| b.cmp(a));
    let nth = counted[START_GATE_FAILURES - 1];
    Some(StartGate {
        failures: counted.len(),
        since: counted[counted.len() - 1],
        until: nth + START_GATE_WINDOW_MILLIS,
    })
}

/// The machine's gate now, from its recorded failures, its starts and any
/// operator's lift. Every reader of the gate calls this, so they all agree.
pub async fn start_gate(
    tx: &mut Transaction<'_, Sqlite>,
    host_id: &str,
    now: i64,
) -> Result<Option<StartGate>, sqlx::Error> {
    let since = now - START_GATE_WINDOW_MILLIS;
    let rows = sqlx::query(
        "SELECT created_at,detail_json FROM fleet_events
          WHERE host_id=? AND kind=? AND created_at>=?",
    )
    .bind(host_id)
    .bind(PLACEMENT_FAILED_EVENT)
    .bind(since)
    .fetch_all(&mut **tx)
    .await?;
    let failures: Vec<i64> = rows
        .iter()
        .filter(|row| {
            let detail: Value =
                serde_json::from_str(&row.get::<String, _>("detail_json")).unwrap_or_default();
            counted_failure(&detail).is_some()
        })
        .map(|row| row.get("created_at"))
        .collect();
    if failures.len() < START_GATE_FAILURES {
        return Ok(None);
    }
    // A start's result arrives within its deadline, so a start issued before
    // the window opened can't have succeeded inside it by much; the margin
    // keeps the read on the index without missing one.
    let last_success: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(r.received_at) FROM host_commands c
           JOIN host_command_results r ON r.command_id=c.id
          WHERE c.host_id=? AND c.kind='start_runner' AND c.issued_at>=?
            AND c.state='succeeded' AND r.disposition='applied'",
    )
    .bind(host_id)
    .bind(since - 10 * 60_000)
    .fetch_one(&mut **tx)
    .await?;
    // An operator's lift resets the count like a successful start (#397). A
    // lift before the window opened can't matter: no counted failure is older.
    let last_lift: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(created_at) FROM fleet_events
          WHERE host_id=? AND kind=? AND created_at>=?",
    )
    .bind(host_id)
    .bind(START_GATE_LIFTED_EVENT)
    .bind(since)
    .fetch_one(&mut **tx)
    .await?;
    Ok(evaluate(&failures, last_success.max(last_lift), now))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;
    const NOW: i64 = 1_000 * MINUTE;

    #[test]
    fn fewer_failures_than_the_threshold_leave_the_machine_in_use() {
        assert_eq!(evaluate(&[], None, NOW), None);
        assert_eq!(evaluate(&[NOW - MINUTE, NOW - 2 * MINUTE], None, NOW), None);
    }

    #[test]
    fn enough_recent_failures_set_the_machine_aside_until_they_age_out() {
        let failures = [NOW - MINUTE, NOW - 4 * MINUTE, NOW - 9 * MINUTE];
        // The third most recent failure leaves the window first.
        let gate = StartGate {
            failures: 3,
            since: NOW - 9 * MINUTE,
            until: NOW - 9 * MINUTE + START_GATE_WINDOW_MILLIS,
        };
        assert_eq!(evaluate(&failures, None, NOW), Some(gate));
        assert_eq!(
            gate.message(),
            "Not accepting new runners: 3 start failures in the last 15 minutes."
        );
        // The cool-down: once that failure is older than the window, it lifts.
        assert_eq!(evaluate(&failures, None, gate.until + 1), None);
        assert!(evaluate(&failures, None, gate.until - 1).is_some());
    }

    #[test]
    fn with_more_failures_the_cool_down_follows_the_third_most_recent() {
        let failures = [
            NOW - 14 * MINUTE,
            NOW - MINUTE,
            NOW - 2 * MINUTE,
            NOW - 3 * MINUTE,
        ];
        assert_eq!(
            evaluate(&failures, None, NOW),
            Some(StartGate {
                failures: 4,
                since: NOW - 14 * MINUTE,
                until: NOW - 3 * MINUTE + START_GATE_WINDOW_MILLIS,
            })
        );
    }

    #[test]
    fn a_successful_start_after_the_failures_lifts_the_gate() {
        let failures = [NOW - 3 * MINUTE, NOW - 4 * MINUTE, NOW - 5 * MINUTE];
        assert!(evaluate(&failures, Some(NOW - 6 * MINUTE), NOW).is_some());
        assert_eq!(evaluate(&failures, Some(NOW - 2 * MINUTE), NOW), None);
        // Only failures after the success count.
        let more = [NOW - MINUTE, NOW - 3 * MINUTE, NOW - 4 * MINUTE];
        assert_eq!(evaluate(&more, Some(NOW - 2 * MINUTE), NOW), None);
    }

    #[test]
    fn failures_outside_the_window_do_not_count() {
        let failures = [NOW - MINUTE, NOW - 2 * MINUTE, NOW - 16 * MINUTE];
        assert_eq!(evaluate(&failures, None, NOW), None);
    }

    #[test]
    fn only_failures_the_machine_could_have_caused_count() {
        use PlacementFailureReason as R;
        assert!(is_start_failure(R::AgentReported, None));
        assert!(is_start_failure(R::AgentReported, Some("dependency")));
        assert!(is_start_failure(R::AgentReported, Some("runtime")));
        assert!(!is_start_failure(R::AgentReported, Some("configuration")));
        assert!(!is_start_failure(R::AgentReported, Some("unsupported")));
        assert!(!is_start_failure(R::AgentReported, Some("cancelled")));
        assert!(is_start_failure(R::StartDeadlineExpired, None));
        assert!(is_start_failure(R::PrepareDeadlineExpired, None));
        assert!(is_start_failure(R::AgentSessionLost, None));
        assert!(is_start_failure(R::HostEpochChanged, None));
        assert!(is_start_failure(R::AgentOutcomeUnknown, None));
        assert!(!is_start_failure(R::RunnerRemovedBeforeStart, None));
        assert!(!is_start_failure(R::OperatorReleased, None));
        // #130: a registration that timed out says nothing about its machine
        // (the cause is usually GitHub, or the whole organization), so it
        // neither counts towards the start gate nor is retried elsewhere.
        assert!(!is_start_failure(R::RegistrationTimedOut, None));
        assert!(!is_start_failure(R::Unknown, None));
    }

    /// #493: the restart takes a failure out of the count, not out of the retry.
    #[test]
    fn a_failure_the_servers_restart_caused_does_not_count() {
        use serde_json::json;
        let lost = json!({"reason": "agent_session_lost"});
        assert_eq!(
            counted_failure(&lost),
            Some(PlacementFailureReason::AgentSessionLost)
        );
        let restarted = json!({"reason": "agent_session_lost", "server_restarted": true});
        assert_eq!(counted_failure(&restarted), None);
        assert!(is_retryable_start_failure(
            PlacementFailureReason::AgentSessionLost,
            None
        ));
        assert_eq!(
            counted_failure(&json!({"reason": "operator_released"})),
            None
        );
    }
}
