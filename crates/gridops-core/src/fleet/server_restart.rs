//! Which failed starts `GridOps`'s own restart caused (#493).
//!
//! While the API is down no machine can fetch its commands, and every machine
//! comes back with a new session. A start that was on its way then fails,
//! although nothing is wrong with the machine. Three of those would close its
//! start gate ([`super::start_health`]) for 15 minutes.
//!
//! The API therefore records when it starts, and when it last heard from any
//! machine before that: about when it stopped. A start counts as broken off by
//! the restart only if its machine was still in contact when the API stopped
//! and the restart came between the start's issue or session and its failure.
//! The failure keeps its reason and is retried as before; it only carries
//! [`SERVER_RESTARTED`], which takes it out of the machine's count.

use serde_json::json;
use sqlx::{Row as _, Sqlite, SqlitePool, Transaction};
use uuid::Uuid;

/// The `fleet_events.kind` the API records at each start. It names no machine,
/// so no machine's event list shows it.
pub const SERVER_STARTED_EVENT: &str = "fleet.server.started";

/// The detail key of a failure caused by a restart of `GridOps`.
pub const SERVER_RESTARTED: &str = "server_restarted";

/// A machine that was heard from this long before the last contact with any
/// machine was still in contact when the API stopped: three heartbeats, so one
/// or two lost ones on a poor connection don't make it look silent.
const IN_CONTACT_MILLIS: i64 = 45_000;

/// How far back starts of the API are read. No prepare or start is allowed
/// more than 20 minutes.
const LOOK_BACK_MILLIS: i64 = 30 * 60_000;

/// Records that the API starts now. Call it before the API answers any
/// machine: the sessions still open are those from before the restart.
///
/// # Errors
/// The database fails.
pub async fn record_start(pool: &SqlitePool, now: i64) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let last_contact: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(last_seen_at) FROM fleet_observation_sessions WHERE ended_at IS NULL",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO fleet_events (id,kind,detail_json,created_at) VALUES (?,?,?,?)")
        .bind(Uuid::new_v4().to_string())
        .bind(SERVER_STARTED_EVENT)
        .bind(json!({"last_contact_at": last_contact}).to_string())
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// A start of the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ServerStart {
    at: i64,
    last_contact_at: i64,
}

/// The session a command was sealed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CommandSession {
    created_at: i64,
    last_seen_at: i64,
}

impl ServerStart {
    /// Whether this restart ended the session: it was in contact when the API
    /// stopped and was never heard from again. A session that outlived the
    /// restart was lost later, by the machine.
    fn ended(self, session: CommandSession) -> bool {
        session.created_at < self.at
            && session.last_seen_at < self.at
            && session.last_seen_at >= self.last_contact_at - IN_CONTACT_MILLIS
    }

    /// Whether the machine, in contact when the API stopped, could not fetch a
    /// command of this session for part of its time because of this restart.
    fn held_up(self, session: CommandSession, issued_at: i64) -> bool {
        session.created_at < self.at
            && session.last_seen_at >= self.last_contact_at - IN_CONTACT_MILLIS
            && issued_at < self.at
    }
}

/// How a prepare or start was lost before the machine had it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lost {
    /// Its session ended or was replaced before it was handed out.
    WithItsSession,
    /// It was handed out, last at this time, and the reply never arrived.
    OnItsWay { handed_out_at: i64 },
    /// Its deadline came first.
    PastItsDeadline { issued_at: i64 },
}

fn broken_off(starts: &[ServerStart], session: CommandSession, lost: Lost) -> bool {
    starts.iter().any(|start| match lost {
        Lost::WithItsSession => start.ended(session),
        // A reply lost well before the stop was lost by the connection.
        Lost::OnItsWay { handed_out_at } => {
            start.ended(session) && handed_out_at >= start.last_contact_at - IN_CONTACT_MILLIS
        }
        Lost::PastItsDeadline { issued_at } => {
            start.ended(session) || start.held_up(session, issued_at)
        }
    })
}

/// Whether a restart of `GridOps` caused the loss of a command sealed to
/// `session_id`, seen at `now`.
pub(super) async fn caused(
    tx: &mut Transaction<'_, Sqlite>,
    session_id: Option<&str>,
    lost: Lost,
    now: i64,
) -> Result<bool, sqlx::Error> {
    // By `fleet_events_host_kind_time_idx`.
    let starts: Vec<ServerStart> = sqlx::query_as::<_, (i64, Option<i64>)>(
        "SELECT created_at,json_extract(detail_json,'$.last_contact_at') FROM fleet_events
          WHERE host_id IS NULL AND kind=? AND created_at BETWEEN ? AND ?",
    )
    .bind(SERVER_STARTED_EVENT)
    .bind(now - LOOK_BACK_MILLIS)
    .bind(now)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .filter_map(|(at, last_contact_at)| {
        Some(ServerStart {
            at,
            last_contact_at: last_contact_at?,
        })
    })
    .collect();
    if starts.is_empty() {
        return Ok(false);
    }
    let session = sqlx::query(
        "SELECT created_at,last_seen_at FROM fleet_observation_sessions WHERE session_id=?",
    )
    .bind(session_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(session.is_some_and(|row| {
        let session = CommandSession {
            created_at: row.get("created_at"),
            last_seen_at: row.get("last_seen_at"),
        };
        broken_off(&starts, session, lost)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000;
    const STOPPED: i64 = 10_000 * SECOND;
    const STARTED: i64 = STOPPED + 20 * SECOND;
    const RESTART: [ServerStart; 1] = [ServerStart {
        at: STARTED,
        last_contact_at: STOPPED,
    }];

    fn session(created_at: i64, last_seen_at: i64) -> CommandSession {
        CommandSession {
            created_at,
            last_seen_at,
        }
    }

    #[test]
    fn a_session_the_restart_ended_excuses_what_was_lost_with_it() {
        let ended = session(STOPPED - 3_600 * SECOND, STOPPED - 11 * SECOND);
        assert!(broken_off(&RESTART, ended, Lost::WithItsSession));
        let handed_out_at = STOPPED - SECOND;
        assert!(broken_off(
            &RESTART,
            ended,
            Lost::OnItsWay { handed_out_at }
        ));
        let issued_at = STOPPED - SECOND;
        assert!(broken_off(
            &RESTART,
            ended,
            Lost::PastItsDeadline { issued_at }
        ));
        // Issued to the old session after the API was back, before the machine was.
        let issued_at = STARTED + SECOND;
        assert!(broken_off(
            &RESTART,
            ended,
            Lost::PastItsDeadline { issued_at }
        ));
        assert!(!broken_off(&[], ended, Lost::WithItsSession));
    }

    #[test]
    fn a_machine_that_was_silent_before_the_stop_is_not_excused() {
        let silent = session(STOPPED - 3_600 * SECOND, STOPPED - 46 * SECOND);
        let issued_at = STOPPED - SECOND;
        for lost in [
            Lost::WithItsSession,
            Lost::OnItsWay {
                handed_out_at: STOPPED,
            },
            Lost::PastItsDeadline { issued_at },
        ] {
            assert!(!broken_off(&RESTART, silent, lost), "{lost:?}");
        }
    }

    #[test]
    fn a_session_lost_after_the_restart_is_the_machines_failure() {
        // One from after the restart, and one that outlived it.
        for session in [
            session(STARTED + SECOND, STARTED + 60 * SECOND),
            session(STOPPED - 3_600 * SECOND, STARTED + SECOND),
        ] {
            assert!(!broken_off(&RESTART, session, Lost::WithItsSession));
            let handed_out_at = STARTED + SECOND;
            assert!(!broken_off(
                &RESTART,
                session,
                Lost::OnItsWay { handed_out_at }
            ));
            let issued_at = STARTED + SECOND;
            assert!(!broken_off(
                &RESTART,
                session,
                Lost::PastItsDeadline { issued_at }
            ));
        }
    }

    #[test]
    fn a_deadline_that_ran_out_across_the_restart_is_excused_in_a_session_that_outlived_it() {
        let outlived = session(STOPPED - 3_600 * SECOND, STARTED + 30 * SECOND);
        let issued_at = STOPPED - 5 * SECOND;
        assert!(broken_off(
            &RESTART,
            outlived,
            Lost::PastItsDeadline { issued_at }
        ));
    }

    #[test]
    fn a_reply_lost_long_before_the_stop_is_not_excused() {
        let ended = session(STOPPED - 3_600 * SECOND, STOPPED);
        let handed_out_at = STOPPED - 46 * SECOND;
        assert!(!broken_off(
            &RESTART,
            ended,
            Lost::OnItsWay { handed_out_at }
        ));
    }
}
