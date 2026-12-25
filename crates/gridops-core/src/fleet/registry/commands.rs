//! Command delivery to agents and result intake.
//!
//! Commands are sealed to the session that held work authority when they were
//! issued and can't be rewritten. Delivery therefore only hands out commands
//! for the agent's current session, one at a time. A command that never left
//! the outbox and no longer can (its session ended or its deadline is too
//! close) is cancelled here, which is also proof that nothing it would have
//! started can exist, so its placement's capacity is released.
//!
//! Results are checked against the stored envelope, recorded once by hash, and
//! move the placement forward. A result for a command that already finished is
//! kept as `stale` and changes nothing.

use serde_json::json;
use sqlx::{Row as _, Sqlite, Transaction};

use super::{AuthenticatedHost, RegistryError, RegistryService, audit_and_event};
use crate::fleet::{
    failure::{PlacementFailure, PlacementFailureReason, fail_placement},
    ids::{AuthoritySessionId, BootstrapReference, HostId},
    protocol::{
        agent::AgentCommandEnvelope,
        outcomes::{AgentCommandResult, CommandOutcome, SuccessEvidence},
    },
    server_restart::{self, Lost, SERVER_RESTARTED},
};

/// A delivered command is offered again if no result arrived within this long.
const REDELIVERY_MILLIS: i64 = 60_000;
/// A command is handed to the agent only with at least this long left before
/// its deadline. The agent checks the deadline by its own clock after fetching
/// what the command needs, and refuses a command it gets too late.
pub(in crate::fleet) const DELIVERY_MARGIN_MILLIS: i64 = 5_000;
const MAX_ATTEMPTS: i64 = 10;

// The three statements below run under the write lock: on every heartbeat,
// every poll that finds an open command, and every handshake. Each names its
// states at the top level so `SQLite` reaches the host's open commands
// through `host_commands_poll_idx(host_id,state,cursor)`. Without that it
// reads every command the host was ever sent: on 2026-11-21 a host with
// 59,136 commands held the write lock for about 550 ms per poll, and every
// other writer timed out behind it (#179).

/// The command to hand the agent next: pending, or delivered with no answer
/// for [`REDELIVERY_MILLIS`] and attempts to spare. The one with the earliest
/// deadline goes first, and of those the oldest (#318): the agent runs one
/// command at a time, so a start allowed 30 s queued behind prepares allowed
/// 20 minutes waited for every one of them and was cancelled undelivered.
/// A command the agent is already running is never taken back. Binds the
/// host, the earliest deadline still deliverable, the session,
/// [`MAX_ATTEMPTS`] and the redelivery cutoff.
pub(super) const NEXT_DELIVERY: &str =
    "SELECT c.id,c.payload_json,c.attempt_count FROM host_commands c
  WHERE c.host_id=? AND c.state IN ('pending','delivered') AND c.deadline_at>?
    AND json_extract(c.payload_json,'$.authority_session_id')=?
    AND (c.state='pending' OR (c.state='delivered' AND c.attempt_count<? AND NOT EXISTS (
         SELECT 1 FROM host_command_attempts a WHERE a.command_id=c.id AND a.recorded_at>?)))
  ORDER BY c.deadline_at,c.cursor LIMIT 1";

/// Open commands that can no longer be delivered (see
/// [`cancel_undeliverable`]). Binds the host, now (the delivered cutoff), and
/// now plus the delivery margin (the pending cutoff). A pending command of an
/// earlier epoch is undeliverable unless its envelope is sealed to the
/// current one: the row's `host_epoch` is its placement's, and a cleanup of a
/// placement from before the host was recovered is sealed to the host's
/// current epoch, which the agent checks, so it can still reach the agent
/// (#316). Every other command is sealed to its row's epoch.
pub(super) const UNDELIVERABLE: &str =
    "SELECT c.id,c.kind,c.state,c.placement_id,c.issued_at,c.deadline_at,c.attempt_count,
        c.host_epoch AS command_epoch,h.epoch AS host_epoch,h.agent_session_id AS current_session,
        json_extract(c.payload_json,'$.authority_session_id') AS command_session
   FROM host_commands c JOIN fleet_hosts h ON h.id=c.host_id
  WHERE c.host_id=? AND c.state IN ('pending','delivered') AND (
    (c.state='delivered' AND c.deadline_at<=?) OR (c.state='pending' AND (
      c.deadline_at<=?
      OR h.agent_session_id IS NULL
      OR json_extract(c.payload_json,'$.authority_session_id') IS NOT h.agent_session_id
      OR (c.host_epoch IS NOT h.epoch
          AND json_extract(c.payload_json,'$.host_epoch') IS NOT h.epoch))))";

/// Commands an earlier session was handed and never answered (see
/// [`settle_unreceived`]). Binds the host, its epoch and the new session.
pub(super) const UNRECEIVED: &str = "SELECT c.id,c.kind,c.state,c.placement_id,c.issued_at,c.deadline_at,c.attempt_count,
    json_extract(c.payload_json,'$.authority_session_id') AS command_session,
    (SELECT MAX(a.recorded_at) FROM host_command_attempts a WHERE a.command_id=c.id AND a.state='delivered') AS handed_out_at
  FROM host_commands c
  WHERE c.host_id=? AND c.host_epoch=? AND c.state IN ('delivered','uncertain')
    AND json_extract(c.payload_json,'$.authority_session_id') IS NOT ?
    AND NOT EXISTS (SELECT 1 FROM host_command_results r WHERE r.command_id=c.id)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultDisposition {
    Applied,
    Stale,
}

impl RegistryService {
    /// The command the agent should run now, if any: the one with the
    /// earliest deadline, then the oldest ([`NEXT_DELIVERY`]). Returns
    /// nothing when the session has no current work authority.
    ///
    /// The agent runs commands one at a time, so it gets them one at a time.
    /// A batch would leave the later commands waiting on the host, where a
    /// deadline can pass before the command runs: on 2026-10-16 three starts
    /// went out together, each took 30 s under load, and the agent refused
    /// the third as expired. Left with no answer, that start held the host
    /// uncertain and without work until the agent restarted. A command that
    /// waits here instead is cancelled once it can't be delivered in time.
    pub async fn poll_commands(
        &self,
        authenticated: &AuthenticatedHost,
        session_id: AuthoritySessionId,
    ) -> Result<Vec<AgentCommandEnvelope>, RegistryError> {
        let now = self.clock.now_millis();
        let host_id = authenticated.host_id.to_string();
        // Agents poll every half second. A host with no open commands has
        // nothing to cancel or deliver, so that poll only reads and never
        // queues behind SQLite's write lock.
        let mut read = self.pool.begin().await?;
        super::ensure_authenticated_generation(&mut read, authenticated, now).await?;
        let open: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM host_commands WHERE host_id=? AND state IN ('pending','delivered'))",
        )
        .bind(&host_id)
        .fetch_one(&mut *read)
        .await?;
        read.commit().await?;
        if !open {
            return Ok(Vec::new());
        }
        let mut tx = self.begin().await?;
        super::ensure_authenticated_generation(&mut tx, authenticated, now).await?;
        cancel_undeliverable(&mut tx, &host_id, now).await?;
        let authorized: bool = sqlx::query_scalar(
            "SELECT agent_session_id=? AND authority_expires_at>? FROM fleet_hosts WHERE id=?",
        )
        .bind(session_id.to_string())
        .bind(now)
        .bind(&host_id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten()
        .unwrap_or(false);
        if !authorized {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        let rows = sqlx::query(NEXT_DELIVERY)
            .bind(&host_id)
            .bind(now + DELIVERY_MARGIN_MILLIS)
            .bind(session_id.to_string())
            .bind(MAX_ATTEMPTS)
            .bind(now - REDELIVERY_MILLIS)
            .fetch_all(&mut *tx)
            .await?;
        let mut commands = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.get("id");
            let attempt = row.get::<i64, _>("attempt_count") + 1;
            sqlx::query("UPDATE host_commands SET state='delivered',attempt_count=? WHERE id=?")
                .bind(attempt)
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO host_command_attempts (command_id,attempt,state,recorded_at)
                 VALUES (?,?,'delivered',?)",
            )
            .bind(&id)
            .bind(attempt)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            commands.push(serde_json::from_str(row.get("payload_json"))?);
        }
        tx.commit().await?;
        Ok(commands)
    }

    /// Returns the sealed registration material for a start command on this
    /// host. It stays readable until the start resolves or the material
    /// expires, so a retried fetch gets the same material and never mints
    /// another upstream registration.
    pub async fn claim_bootstrap(
        &self,
        authenticated: &AuthenticatedHost,
        reference: BootstrapReference,
    ) -> Result<String, RegistryError> {
        let mut tx = self.begin().await?;
        let now = self.clock.now_millis();
        super::ensure_authenticated_generation(&mut tx, authenticated, now).await?;
        let sealed: Option<String> = sqlx::query_scalar(
            "SELECT sealed FROM fleet_bootstrap_material
              WHERE reference=? AND host_id=? AND sealed IS NOT NULL AND expires_at>?",
        )
        .bind(reference.to_string())
        .bind(authenticated.host_id.to_string())
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        let Some(sealed) = sealed else {
            return Err(RegistryError::NotFound);
        };
        sqlx::query(
            "UPDATE fleet_bootstrap_material SET claimed_at=COALESCE(claimed_at,?) WHERE reference=?",
        )
        .bind(now)
        .bind(reference.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.vault
            .open(&sealed)
            .map_err(|_| RegistryError::InvalidRequest("bootstrap material is unreadable"))
    }

    pub async fn record_command_result(
        &self,
        authenticated: &AuthenticatedHost,
        result: &AgentCommandResult,
    ) -> Result<ResultDisposition, RegistryError> {
        let mut tx = self.begin().await?;
        let now = self.clock.now_millis();
        super::ensure_authenticated_generation(&mut tx, authenticated, now).await?;
        let Some(row) = sqlx::query(
            "SELECT id,kind,state,placement_id,payload_json,attempt_count FROM host_commands
              WHERE id=? AND host_id=?",
        )
        .bind(result.command_id.to_string())
        .bind(authenticated.host_id.to_string())
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Err(RegistryError::NotFound);
        };
        let envelope: AgentCommandEnvelope = serde_json::from_str(row.get("payload_json"))?;
        result
            .validate_against(&envelope)
            .map_err(|_| RegistryError::InvalidRequest("result does not match its command"))?;
        let encoded = serde_json::to_string(result)?;
        let result_hash = crate::crypto::hash_token(&encoded);
        if let Some(disposition) = sqlx::query_scalar::<_, String>(
            "SELECT disposition FROM host_command_results WHERE command_id=? AND result_hash=?",
        )
        .bind(result.command_id.to_string())
        .bind(&result_hash)
        .fetch_optional(&mut *tx)
        .await?
        {
            tx.commit().await?;
            return Ok(if disposition == "applied" {
                ResultDisposition::Applied
            } else {
                ResultDisposition::Stale
            });
        }
        let state: String = row.get("state");
        // A command that went uncertain because its deadline passed without
        // a result still waits for one: the agent may have run it and lost
        // the reply. Its late result settles the command.
        let late = state == "uncertain"
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM host_command_results WHERE command_id=? AND disposition='applied')",
            )
            .bind(result.command_id.to_string())
            .fetch_one(&mut *tx)
            .await?;
        let terminal = !late
            && matches!(
                state.as_str(),
                "succeeded" | "failed" | "uncertain" | "cancelled"
            );
        let disposition = if terminal {
            ResultDisposition::Stale
        } else {
            ResultDisposition::Applied
        };
        sqlx::query(
            "INSERT INTO host_command_results (id,command_id,result_hash,disposition,result_json,received_at)
             VALUES (?,?,?,?,?,?)",
        )
        .bind(result.result_id.to_string())
        .bind(result.command_id.to_string())
        .bind(&result_hash)
        .bind(if terminal { "stale" } else { "applied" })
        .bind(&encoded)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        if !terminal {
            let next = match &result.outcome {
                CommandOutcome::Accepted { .. } => "accepted",
                CommandOutcome::Running { .. } => "running",
                CommandOutcome::Succeeded { .. } => "succeeded",
                CommandOutcome::Failed { .. } => "failed",
                CommandOutcome::Uncertain { .. } => "uncertain",
            };
            sqlx::query("UPDATE host_commands SET state=? WHERE id=?")
                .bind(next)
                .bind(result.command_id.to_string())
                .execute(&mut *tx)
                .await?;
            let attempt = row.get::<i64, _>("attempt_count").max(1);
            {
                sqlx::query(
                    "INSERT INTO host_command_attempts (command_id,attempt,state,recorded_at)
                     VALUES (?,?,?,?) ON CONFLICT(command_id,attempt) DO UPDATE SET state=excluded.state,recorded_at=excluded.recorded_at",
                )
                .bind(result.command_id.to_string())
                .bind(attempt)
                .bind(next)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            if let Some(placement_id) = row.get::<Option<String>, _>("placement_id") {
                if !late {
                    apply_to_placement(&mut tx, &placement_id, row.get("kind"), result, now)
                        .await?;
                } else if placement_is_uncertain(&mut tx, &placement_id).await? {
                    // Only a placement still waiting on this answer moves.
                    apply_to_placement(&mut tx, &placement_id, row.get("kind"), result, now)
                        .await?;
                    keep_uncertain_while_unsettled(&mut tx, &placement_id, now).await?;
                }
            }
            audit_and_event(
                &mut tx,
                None,
                Some(authenticated.host_id),
                "fleet.command.result",
                "command",
                &result.command_id.to_string(),
                json!({"kind": row.get::<String, _>("kind"), "state": next}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(disposition)
    }
}

/// Moves a placement forward from a command outcome.
async fn apply_to_placement(
    tx: &mut Transaction<'_, Sqlite>,
    placement_id: &str,
    kind: &str,
    result: &AgentCommandResult,
    now: i64,
) -> Result<(), RegistryError> {
    if kind == "start_runner"
        && !matches!(
            result.outcome,
            CommandOutcome::Accepted { .. } | CommandOutcome::Running { .. }
        )
    {
        erase_bootstrap(tx, placement_id, now).await?;
    }
    let next = match (&result.outcome, kind) {
        (CommandOutcome::Accepted { .. } | CommandOutcome::Running { .. }, _) => return Ok(()),
        (CommandOutcome::Succeeded { .. }, "prepare_environment") => "registering",
        (CommandOutcome::Succeeded { .. }, "start_runner") => {
            sqlx::query(
                "UPDATE capacity_allocations SET state='committed',updated_at=?
                  WHERE placement_id=? AND state='reserved'",
            )
            .bind(now)
            .bind(placement_id)
            .execute(&mut **tx)
            .await?;
            "running"
        }
        (CommandOutcome::Succeeded { .. }, "stop") => "stopped",
        (CommandOutcome::Succeeded { evidence }, "cleanup") => {
            if matches!(evidence.as_ref(), SuccessEvidence::Cleaned { .. }) {
                release(tx, placement_id, now).await?;
                "cleaned"
            } else {
                return Ok(());
            }
        }
        (CommandOutcome::Succeeded { .. }, _) => return Ok(()),
        // A prepare or start that failed outright never created a runtime
        // object: the agent journals ownership only on success.
        (CommandOutcome::Failed { .. }, "prepare_environment" | "start_runner") => {
            release(tx, placement_id, now).await?;
            fail_placement(
                tx,
                placement_id,
                None,
                &agent_reported(kind, &result.outcome),
                None,
                now,
            )
            .await?;
            return Ok(());
        }
        (CommandOutcome::Failed { .. }, _) => return Ok(()),
        // A prepare never starts a runner and nothing can start one in an
        // environment the server never learned, so one that ended unknown
        // fails like one that failed outright. Held uncertain, it would keep
        // the whole host from work: on 2026-10-21 a reboot during a prepare
        // locked a host for over an hour.
        (CommandOutcome::Uncertain { .. }, "prepare_environment") => {
            release(tx, placement_id, now).await?;
            fail_placement(
                tx,
                placement_id,
                None,
                &agent_reported(kind, &result.outcome),
                None,
                now,
            )
            .await?;
            return Ok(());
        }
        // An inspect changes nothing; a later one checks again.
        (CommandOutcome::Uncertain { .. }, "inspect") => return Ok(()),
        (CommandOutcome::Uncertain { .. }, _) => "uncertain",
    };
    sqlx::query("UPDATE workload_placements SET state=?,updated_at=? WHERE id=?")
        .bind(next)
        .bind(now)
        .bind(placement_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// "prepare" or "start", for messages about a command of this kind.
fn command_noun(kind: &str) -> &str {
    match kind {
        "prepare_environment" => "prepare",
        "start_runner" => "start",
        other => other,
    }
}

/// The stable `snake_case` name an agent code is serialized with.
fn code_name<T: serde::Serialize>(code: &T) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The cause recorded when the agent's own answer to a prepare or start
/// failed the placement: what it said, and nothing it did not.
fn agent_reported(kind: &str, outcome: &CommandOutcome) -> PlacementFailure {
    let noun = command_noun(kind);
    match outcome {
        CommandOutcome::Failed {
            code,
            retryable,
            diagnostic,
        } => {
            let agent_code = code_name(code);
            let diagnostic_code = diagnostic
                .as_ref()
                .map(|reference| code_name(&reference.code));
            let detail = diagnostic_code
                .as_ref()
                .map_or_else(String::new, |code| format!(", diagnostic {code}"));
            let message = format!(
                "The agent reported that the {noun} command failed ({agent_code}{detail})."
            );
            let failure = PlacementFailure::new(PlacementFailureReason::AgentReported, message)
                .with("command_kind", kind)
                .with("agent_code", agent_code)
                .with("retryable", *retryable);
            match diagnostic_code {
                Some(code) => failure.with("diagnostic_code", code),
                None => failure,
            }
        }
        CommandOutcome::Uncertain { code, .. } => {
            let agent_code = code_name(code);
            PlacementFailure::new(
                PlacementFailureReason::AgentOutcomeUnknown,
                format!(
                    "The agent could not say whether the {noun} command ran ({agent_code}); a {noun} that ends unknown fails the placement."
                ),
            )
            .with("command_kind", kind)
            .with("agent_code", agent_code)
        }
        _ => PlacementFailure::unknown().with("command_kind", kind),
    }
}

/// Registration material is single-use: once a start resolves it is erased.
pub(super) async fn erase_bootstrap(
    tx: &mut Transaction<'_, Sqlite>,
    placement_id: &str,
    now: i64,
) -> Result<(), RegistryError> {
    sqlx::query(
        "UPDATE fleet_bootstrap_material SET sealed=NULL,erased_at=?
          WHERE placement_id=? AND erased_at IS NULL",
    )
    .bind(now)
    .bind(placement_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records that nothing of this placement can exist on the host and frees
/// its capacity.
pub(super) async fn release(
    tx: &mut Transaction<'_, Sqlite>,
    placement_id: &str,
    now: i64,
) -> Result<(), RegistryError> {
    sqlx::query(
        "UPDATE workload_placements SET
           local_absence_proven_at=COALESCE(local_absence_proven_at,?),
           delayed_starts_excluded_at=COALESCE(delayed_starts_excluded_at,?),updated_at=?
         WHERE id=?",
    )
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(placement_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE capacity_allocations SET state='released',released_at=?,updated_at=?
          WHERE placement_id=? AND state!='released'",
    )
    .bind(now)
    .bind(now)
    .bind(placement_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn placement_is_uncertain(
    tx: &mut Transaction<'_, Sqlite>,
    placement_id: &str,
) -> Result<bool, RegistryError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM workload_placements WHERE id=? AND state='uncertain')",
    )
    .bind(placement_id)
    .fetch_one(&mut **tx)
    .await?)
}

/// A placement stays uncertain while any other command that could have
/// changed its workload is still unanswered.
async fn keep_uncertain_while_unsettled(
    tx: &mut Transaction<'_, Sqlite>,
    placement_id: &str,
    now: i64,
) -> Result<(), RegistryError> {
    sqlx::query(
        "UPDATE workload_placements SET state='uncertain',updated_at=?
          WHERE id=? AND state!='uncertain' AND EXISTS (
            SELECT 1 FROM host_commands c WHERE c.placement_id=workload_placements.id
              AND c.state='uncertain' AND c.kind!='inspect')",
    )
    .bind(now)
    .bind(placement_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Settles commands that a reconnecting agent never received.
///
/// The agent journals a command before acting on it, and before this
/// handshake it delivered the result of everything it journaled. A command
/// delivered to one of its earlier sessions that still has no result was
/// therefore lost on the way (a poll reply that never arrived), and it never
/// will run: the agent refuses envelopes bound to another session. Such a
/// prepare or start created nothing, so its capacity is released and the
/// placement fails; any other command leaves the workload as it was, so an
/// uncertain placement goes back to `running` for the reconciler to inspect.
pub(super) async fn settle_unreceived(
    tx: &mut Transaction<'_, Sqlite>,
    host_id: HostId,
    epoch: i64,
    session_id: &str,
    now: i64,
) -> Result<(), RegistryError> {
    let rows = sqlx::query(UNRECEIVED)
        .bind(host_id.to_string())
        .bind(epoch)
        .bind(session_id)
        .fetch_all(&mut **tx)
        .await?;
    let mut touched = Vec::new();
    for row in rows {
        let id: String = row.get("id");
        let kind: String = row.get("kind");
        sqlx::query("UPDATE host_commands SET state='cancelled' WHERE id=?")
            .bind(&id)
            .execute(&mut **tx)
            .await?;
        audit_and_event(
            tx,
            None,
            Some(host_id),
            "fleet.command.unreceived",
            "command",
            &id,
            json!({"kind": kind}),
            now,
        )
        .await?;
        let Some(placement_id) = row.get::<Option<String>, _>("placement_id") else {
            continue;
        };
        if kind == "prepare_environment" || kind == "start_runner" {
            erase_bootstrap(tx, &placement_id, now).await?;
            release(tx, &placement_id, now).await?;
            let noun = command_noun(&kind);
            let cause = PlacementFailure::new(
                PlacementFailureReason::AgentSessionLost,
                format!(
                    "The agent reconnected without having received the {noun} command, which was delivered to an earlier session."
                ),
            );
            let lost = Lost::OnItsWay {
                handed_out_at: row
                    .get::<Option<i64>, _>("handed_out_at")
                    .unwrap_or_else(|| row.get("issued_at")),
            };
            let session: Option<String> = row.get("command_session");
            let cause = if server_restart::caused(tx, session.as_deref(), lost, now).await? {
                cause.with(SERVER_RESTARTED, true)
            } else {
                cause
            };
            fail_placement(
                tx,
                &placement_id,
                Some(&["preparing", "registering", "starting", "uncertain"]),
                &with_timing(
                    cause,
                    &kind,
                    row.get::<String, _>("state") == "delivered",
                    row.get("issued_at"),
                    row.get("deadline_at"),
                    row.get("attempt_count"),
                    now,
                )
                .with("session", "reconnected"),
                None,
                now,
            )
            .await?;
        } else if kind != "inspect" {
            // An unanswered inspect never made its placement uncertain.
            touched.push(placement_id);
        }
    }
    for placement_id in touched {
        sqlx::query(
            "UPDATE workload_placements SET state='running',updated_at=?
              WHERE id=? AND state='uncertain'",
        )
        .bind(now)
        .bind(&placement_id)
        .execute(&mut **tx)
        .await?;
        keep_uncertain_while_unsettled(tx, &placement_id, now).await?;
    }
    Ok(())
}

/// Whether a restart of `GridOps` kept this pending command from its machine
/// (#493), by a row of [`UNDELIVERABLE`]. One of an earlier epoch was lost by
/// the machine's recovery.
async fn lost_by_a_restart(
    tx: &mut Transaction<'_, Sqlite>,
    row: &sqlx::sqlite::SqliteRow,
    now: i64,
) -> Result<bool, RegistryError> {
    let current: Option<String> = row.get("current_session");
    let session: Option<String> = row.get("command_session");
    let lost = if current.is_none() || current != session {
        Lost::WithItsSession
    } else if row.get::<i64, _>("command_epoch") == row.get::<i64, _>("host_epoch") {
        Lost::PastItsDeadline {
            issued_at: row.get("issued_at"),
            deadline_at: row.get("deadline_at"),
        }
    } else {
        return Ok(false);
    };
    Ok(server_restart::caused(tx, session.as_deref(), lost, now).await?)
}

/// Adds what is known about a command's timing to a cause: how long ago it
/// was issued, how long it was allowed, whether the API ever handed it out.
fn with_timing(
    failure: PlacementFailure,
    kind: &str,
    delivered: bool,
    issued_at: i64,
    deadline_at: i64,
    attempts: i64,
    now: i64,
) -> PlacementFailure {
    failure
        .with("command_kind", kind)
        .with("delivered", delivered)
        .with("attempts", attempts)
        .with("elapsed_ms", now - issued_at)
        .with("allowed_ms", deadline_at - issued_at)
}

/// Why a prepare or start command that can no longer be delivered failed its
/// placement, from what the row says: a session that ended or changed, an
/// epoch that moved, or a deadline that passed, in that order, because the
/// first three would have stranded the command whatever its deadline.
fn undeliverable_cause(
    kind: &str,
    delivered: bool,
    row: &sqlx::sqlite::SqliteRow,
    now: i64,
) -> PlacementFailure {
    let noun = command_noun(kind);
    let (issued_at, deadline_at): (i64, i64) = (row.get("issued_at"), row.get("deadline_at"));
    let current: Option<String> = row.get("current_session");
    let command_session: Option<String> = row.get("command_session");
    let (command_epoch, host_epoch): (i64, i64) = (row.get("command_epoch"), row.get("host_epoch"));
    let deadline_reason = if kind == "start_runner" {
        PlacementFailureReason::StartDeadlineExpired
    } else {
        PlacementFailureReason::PrepareDeadlineExpired
    };
    let allowed = deadline_at - issued_at;
    let elapsed = now - issued_at;
    let (cause, session) = if delivered {
        (
            PlacementFailure::new(
                PlacementFailureReason::PrepareDeadlineExpired,
                format!(
                    "The {noun} command was delivered but the agent did not answer within {allowed} ms."
                ),
            ),
            None,
        )
    } else if current.is_none() {
        (
            PlacementFailure::new(
                PlacementFailureReason::AgentSessionLost,
                format!("The agent's session ended before the {noun} command could be delivered."),
            ),
            Some("ended"),
        )
    } else if current != command_session {
        (
            PlacementFailure::new(
                PlacementFailureReason::AgentSessionLost,
                format!(
                    "The agent reconnected with a new session before the {noun} command could be delivered."
                ),
            ),
            Some("replaced"),
        )
    } else if command_epoch != host_epoch {
        (
            PlacementFailure::new(
                PlacementFailureReason::HostEpochChanged,
                format!(
                    "The machine was re-enrolled or recovered before the {noun} command could be delivered."
                ),
            ),
            None,
        )
    } else if deadline_at <= now + DELIVERY_MARGIN_MILLIS {
        (
            PlacementFailure::new(
                deadline_reason,
                format!(
                    "The {noun} command could not be delivered to the agent before its deadline ({allowed} ms allowed, {elapsed} ms elapsed)."
                ),
            )
            .with("delivery_margin_ms", DELIVERY_MARGIN_MILLIS),
            None,
        )
    } else {
        (PlacementFailure::unknown(), None)
    };
    let cause = with_timing(
        cause,
        kind,
        delivered,
        issued_at,
        deadline_at,
        row.get("attempt_count"),
        now,
    );
    match session {
        Some(session) => cause.with("session", session),
        None => cause,
    }
}

/// The event each command cancelled because its deadline came before it
/// could be delivered writes on its machine, with the command's `kind`
/// (#318). Fleet health counts them into the `undelivered-commands` concern.
pub const COMMAND_UNDELIVERED_EVENT: &str = "fleet.command.undelivered";

/// Cancels pending commands that can no longer be delivered: their session
/// ended or their deadline is within the delivery margin. A delivered command
/// past its deadline is uncertain, because the agent may have acted on it.
/// Only commands that can change a workload make its placement uncertain; an
/// unanswered `inspect` leaves the placement as it was, and a later inspect
/// checks again. An unanswered prepare fails its placement, as an uncertain
/// one does (see `apply_to_placement`).
///
/// A pending command of any kind cancelled because its deadline came first
/// is logged and recorded on its machine as a
/// [`COMMAND_UNDELIVERED_EVENT`] (#318): the machine's queue did not clear
/// in time, which is how starts starved behind slow prepares on the lossy host.
pub(super) async fn cancel_undeliverable(
    tx: &mut Transaction<'_, Sqlite>,
    host_id: &str,
    now: i64,
) -> Result<(), RegistryError> {
    let rows = sqlx::query(UNDELIVERABLE)
        .bind(host_id)
        .bind(now)
        .bind(now + DELIVERY_MARGIN_MILLIS)
        .fetch_all(&mut **tx)
        .await?;
    for row in rows {
        let id: String = row.get("id");
        let delivered = row.get::<String, _>("state") == "delivered";
        sqlx::query("UPDATE host_commands SET state=? WHERE id=?")
            .bind(if delivered { "uncertain" } else { "cancelled" })
            .bind(&id)
            .execute(&mut **tx)
            .await?;
        let kind: String = row.get("kind");
        // A prepare the machine was handed and didn't answer counts: the agent
        // keeps it across a restart, and answers late if it can.
        let restarted = !delivered && lost_by_a_restart(tx, &row, now).await?;
        if !delivered && row.get::<i64, _>("deadline_at") <= now + DELIVERY_MARGIN_MILLIS {
            record_undelivered(tx, host_id, &id, &kind, &row, restarted, now).await?;
        }
        let Some(placement_id) = row.get::<Option<String>, _>("placement_id") else {
            continue;
        };
        if delivered && kind == "inspect" {
            continue;
        }
        if delivered && kind != "prepare_environment" {
            sqlx::query("UPDATE workload_placements SET state='uncertain',updated_at=? WHERE id=?")
                .bind(now)
                .bind(&placement_id)
                .execute(&mut **tx)
                .await?;
        } else if kind == "prepare_environment" || kind == "start_runner" {
            erase_bootstrap(tx, &placement_id, now).await?;
            release(tx, &placement_id, now).await?;
            let mut cause = undeliverable_cause(&kind, delivered, &row, now);
            if restarted {
                cause = cause.with(SERVER_RESTARTED, true);
            }
            fail_placement(tx, &placement_id, None, &cause, None, now).await?;
        }
    }
    Ok(())
}

/// Logs a pending command whose deadline came before it could be delivered
/// and records it on its machine (see [`cancel_undeliverable`]).
async fn record_undelivered(
    tx: &mut Transaction<'_, Sqlite>,
    host_id: &str,
    command_id: &str,
    kind: &str,
    row: &sqlx::sqlite::SqliteRow,
    restarted: bool,
    now: i64,
) -> Result<(), RegistryError> {
    let (issued_at, deadline_at): (i64, i64) = (row.get("issued_at"), row.get("deadline_at"));
    let placement_id: Option<String> = row.get("placement_id");
    tracing::warn!(
        host = host_id,
        command = command_id,
        kind,
        placement = placement_id.as_deref().unwrap_or(""),
        allowed_ms = deadline_at - issued_at,
        elapsed_ms = now - issued_at,
        restarted,
        "a command expired on its machine's queue before it could be delivered"
    );
    audit_and_event(
        tx,
        None,
        Some(host_id.parse()?),
        COMMAND_UNDELIVERED_EVENT,
        "command",
        command_id,
        json!({
            "kind": kind,
            "placement_id": placement_id,
            "allowed_ms": deadline_at - issued_at,
            "elapsed_ms": now - issued_at,
            "delivery_margin_ms": DELIVERY_MARGIN_MILLIS,
            SERVER_RESTARTED: restarted,
        }),
        now,
    )
    .await
}
