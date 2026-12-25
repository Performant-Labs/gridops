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
//! and the restart ended its session or ran out its deadline.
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

/// How long after the API's start a command may still be held up by it: the
/// machines come back one by one, a poll left hanging takes 40 s to give up.
const CATCH_UP_MILLIS: i64 = 45_000;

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
    last_seen_at: i64,
    ended_at: Option<i64>,
}

impl ServerStart {
    /// Whether the machine was still in contact when the API stopped.
    fn in_contact(self, session: CommandSession) -> bool {
        session.last_seen_at >= self.last_contact_at - IN_CONTACT_MILLIS
    }

    /// Whether this restart ended the session: it was open and in contact when
    /// the API stopped, and was never heard from again. A session that outlived
    /// the restart was lost later, by the machine.
    fn ended(self, session: CommandSession) -> bool {
        self.in_contact(session)
            && session.last_seen_at < self.at
            && session.ended_at.is_none_or(|ended_at| ended_at >= self.at)
    }
}

/// How a command was lost before the machine had it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lost {
    /// Its session ended or was replaced before it was handed out.
    WithItsSession,
    /// It was handed out, last at this time, and the reply never arrived.
    OnItsWay { handed_out_at: i64 },
    /// Its deadline came first.
    PastItsDeadline { issued_at: i64, deadline_at: i64 },
}

fn broken_off(starts: &[ServerStart], session: CommandSession, lost: Lost) -> bool {
    starts.iter().any(|start| match lost {
        Lost::WithItsSession => start.ended(session),
        // A reply lost well before the stop was lost by the connection.
        Lost::OnItsWay { handed_out_at } => {
            start.ended(session) && handed_out_at >= start.last_contact_at - IN_CONTACT_MILLIS
        }
        // Only a deadline that fell while the API was away, or the machines were
        // still coming back to it.
        Lost::PastItsDeadline {
            issued_at,
            deadline_at,
        } => {
            start.in_contact(session)
                && issued_at < start.at
                && (start.last_contact_at..=start.at + CATCH_UP_MILLIS).contains(&deadline_at)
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
    let Some(session) = sqlx::query(
        "SELECT created_at,last_seen_at,ended_at FROM fleet_observation_sessions WHERE session_id=?",
    )
    .bind(session_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(false);
    };
    // A restart before the session began did nothing to it. By
    // `fleet_events_host_kind_time_idx`.
    let starts: Vec<ServerStart> = sqlx::query_as::<_, (i64, Option<i64>)>(
        "SELECT created_at,json_extract(detail_json,'$.last_contact_at') FROM fleet_events
          WHERE host_id IS NULL AND kind=? AND created_at>? AND created_at<=?",
    )
    .bind(SERVER_STARTED_EVENT)
    .bind(session.get::<i64, _>("created_at"))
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
    let session = CommandSession {
        last_seen_at: session.get("last_seen_at"),
        ended_at: session.get("ended_at"),
    };
    Ok(broken_off(&starts, session, lost))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000;
    const STOPPED: i64 = 10_000 * SECOND;
    /// A long outage: contact is measured against the stop, not the start.
    const STARTED: i64 = STOPPED + 600 * SECOND;
    const RESTART: [ServerStart; 1] = [ServerStart {
        at: STARTED,
        last_contact_at: STOPPED,
    }];

    fn session(last_seen_at: i64, ended_at: Option<i64>) -> CommandSession {
        CommandSession {
            last_seen_at,
            ended_at,
        }
    }

    fn deadline(issued_at: i64, deadline_at: i64) -> Lost {
        Lost::PastItsDeadline {
            issued_at,
            deadline_at,
        }
    }

    #[test]
    fn a_session_the_restart_ended_excuses_what_was_lost_with_it() {
        for ended_at in [None, Some(STARTED + SECOND)] {
            let ended = session(STOPPED - 11 * SECOND, ended_at);
            assert!(broken_off(&RESTART, ended, Lost::WithItsSession));
            let handed_out_at = STOPPED - SECOND;
            assert!(broken_off(
                &RESTART,
                ended,
                Lost::OnItsWay { handed_out_at }
            ));
            assert!(!broken_off(&[], ended, Lost::WithItsSession));
        }
    }

    #[test]
    fn one_restart_after_another_still_excuses_a_machine_that_was_away_between_them() {
        let twice = [
            RESTART[0],
            ServerStart {
                at: STARTED + 300 * SECOND,
                last_contact_at: STARTED + 290 * SECOND,
            },
        ];
        let ended = session(STOPPED, Some(STARTED + 301 * SECOND));
        assert!(broken_off(&twice, ended, Lost::WithItsSession));
    }

    #[test]
    fn a_machine_that_was_silent_before_the_stop_is_not_excused() {
        let silent = session(STOPPED - 46 * SECOND, Some(STARTED + SECOND));
        for lost in [
            Lost::WithItsSession,
            Lost::OnItsWay {
                handed_out_at: STOPPED,
            },
            deadline(STOPPED - SECOND, STOPPED + 29 * SECOND),
        ] {
            assert!(!broken_off(&RESTART, silent, lost), "{lost:?}");
        }
    }

    #[test]
    fn a_session_the_machine_lost_itself_is_its_own_failure() {
        for (last_seen_at, ended_at) in [
            // It outlived the restart, and was lost later.
            (STARTED + SECOND, Some(STARTED + 60 * SECOND)),
            // The agent had already replaced it when the API stopped.
            (STOPPED - 5 * SECOND, Some(STOPPED - 2 * SECOND)),
        ] {
            let lost = session(last_seen_at, ended_at);
            assert!(!broken_off(&RESTART, lost, Lost::WithItsSession));
            let handed_out_at = STARTED + SECOND;
            assert!(!broken_off(
                &RESTART,
                lost,
                Lost::OnItsWay { handed_out_at }
            ));
        }
    }

    #[test]
    fn a_deadline_is_excused_only_when_it_fell_in_the_outage() {
        let outlived = session(STARTED + 1_200 * SECOND, None);
        let issued_at = STOPPED - 5 * SECOND;
        for (deadline_at, excused) in [
            (STOPPED - SECOND, false),
            (STOPPED + 25 * SECOND, true),
            (STARTED + 45 * SECOND, true),
            // A prepare that waited behind a slow one long after the restart.
            (STARTED + 46 * SECOND, false),
        ] {
            assert_eq!(
                broken_off(&RESTART, outlived, deadline(issued_at, deadline_at)),
                excused,
                "{deadline_at}"
            );
        }
        let issued_at = STARTED + SECOND;
        let deadline_at = STARTED + 31 * SECOND;
        assert!(!broken_off(
            &RESTART,
            outlived,
            deadline(issued_at, deadline_at)
        ));
    }

    #[test]
    fn a_reply_lost_long_before_the_stop_is_not_excused() {
        let ended = session(STOPPED, None);
        let handed_out_at = STOPPED - 46 * SECOND;
        assert!(!broken_off(
            &RESTART,
            ended,
            Lost::OnItsWay { handed_out_at }
        ));
    }
}
