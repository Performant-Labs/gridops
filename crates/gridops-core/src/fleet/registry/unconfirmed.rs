//! Placements nobody can confirm, and the administrator's repair.
//!
//! A placement is `uncertain` when a command that could have changed its
//! workload went unanswered: its deadline passed, or the agent stopped part
//! way through it. Until it settles the host takes no new work, though it
//! keeps its work authority so the reconciler's cleanup reaches the agent,
//! whose `Cleaned` proof settles it (#316). Agents settle most of these
//! themselves when they reconnect (see `settle_unreceived`); what's left
//! needs a decision, which this repair records. It takes the same
//! transitions as that automatic settlement:
//! a placement whose runner the agent confirmed goes back to `running` so the
//! reconciler inspects it and cleans it up with the agent's proof; one whose
//! start was never confirmed releases its capacity and fails, on the
//! administrator's word instead of the agent's journal.
//!
//! A `running` placement can be lost with its machine too (#422): the machine
//! stopped answering for good, or came back without its data directory, so no
//! agent can prove the runner gone, and the placement would hold its pool's
//! place and its share of the machine's budget for ever. The repair takes such
//! a placement as well, the same way, when the machine has sent no heartbeat
//! for [`QUEUE_TIMEOUT_MILLIS`](crate::fleet::targets::QUEUE_TIMEOUT_MILLIS)
//! or the placement belongs to an earlier epoch of it
//! ([`placement_out_of_sight!`](crate::placement_out_of_sight)). It is only
//! ever the administrator's word that the machine is gone: nothing releases
//! such a placement by itself, and a cleanup addressed by the placement can't
//! stand in for it.

use serde::Serialize;
use serde_json::json;
use sqlx::{Row as _, SqliteConnection};

use super::{
    RegistryError, RegistryService, audit_and_event,
    commands::{erase_bootstrap, release},
    ensure_system_admin, require_user,
};
use crate::fleet::{
    Principal,
    failure::{PlacementFailure, fail_placement},
    ids::{HostId, PlacementId},
};

/// What repairing a placement does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Repair {
    /// The agent confirmed the runner started: it goes back to `running`, and
    /// the reconciler inspects and cleans it up with the agent's proof.
    Reinspect,
    /// The start was never confirmed: its capacity is released and it fails.
    Release,
    /// The placement was running when its machine was lost (silent, or an
    /// earlier epoch): nothing can ask the machine about it, so its capacity
    /// is released and it fails, on the administrator's word that the machine
    /// is gone. The runner may still exist there.
    ReleaseLost,
}

/// The command a placement is waiting on.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnansweredCommand {
    pub kind: String,
    pub issued_at: i64,
    /// The agent reported it stopped part way through the command, so even
    /// it doesn't know the outcome. Otherwise no answer arrived at all.
    pub interrupted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnconfirmedPlacement {
    pub placement_id: String,
    pub runner_id: Option<String>,
    pub runner_name: Option<String>,
    pub pool_id: String,
    pub pool_name: Option<String>,
    /// When the placement became unconfirmed.
    pub since: i64,
    pub command: Option<UnansweredCommand>,
    pub repair: Repair,
}

/// The host's `uncertain` placements, oldest first, read without a principal:
/// fleet health's live view ([`super::host_live_reads`]) reads them as the
/// system-wide read it is. They are what keeps the machine from taking new
/// work, so a `running` placement lost with its machine is not among them;
/// [`host_repairable`] lists those too.
pub(super) async fn host_unconfirmed(
    connection: &mut SqliteConnection,
    host_id: &str,
) -> Result<Vec<UnconfirmedPlacement>, sqlx::Error> {
    listed(connection, host_id, false).await
}

/// What an administrator can repair on the host, oldest first: its
/// `uncertain` placements, and its `running` ones lost with it (#422), as
/// [`RegistryService::unconfirmed_placements`] reads them after its
/// administrator check.
async fn host_repairable(
    connection: &mut SqliteConnection,
    host_id: &str,
) -> Result<Vec<UnconfirmedPlacement>, sqlx::Error> {
    listed(connection, host_id, true).await
}

/// The statement of the list: the host's placements in `uncertain`, and with
/// `lost` the `running` ones that are out of sight too, both through
/// `workload_placements_host_idx (host_id,state)`, named, and the host joined
/// after it, because the planner otherwise starts from the state or, with
/// statistics, from the hosts.
pub(super) fn list_sql(lost: bool) -> String {
    let which = if lost {
        format!("p.state IN ('uncertain','running') AND (p.state='uncertain' OR {LOST})")
    } else {
        "p.state='uncertain'".to_owned()
    };
    format!(
        "SELECT p.id,p.state,p.updated_at,p.runner_id,r.name AS runner_name,i.pool_id,pool.name AS pool_name,
                {STARTED} AS started,
                c.kind,c.issued_at,
                EXISTS (SELECT 1 FROM host_command_results res
                         WHERE res.command_id=c.id AND res.disposition='applied') AS interrupted
           FROM workload_placements p INDEXED BY workload_placements_host_idx
          CROSS JOIN fleet_hosts h ON h.id=p.host_id
           JOIN workload_intents i ON i.id=p.intent_id
           LEFT JOIN runners r ON r.id=p.runner_id
           LEFT JOIN runner_pools pool ON pool.id=i.pool_id
           LEFT JOIN host_commands c ON c.id=(
             SELECT u.id FROM host_commands u WHERE u.placement_id=p.id
                AND u.state='uncertain' AND u.kind!='inspect' ORDER BY u.cursor DESC LIMIT 1)
          WHERE p.host_id=? AND {which}
          ORDER BY p.updated_at,p.id"
    )
}

async fn listed(
    connection: &mut SqliteConnection,
    host_id: &str,
    lost: bool,
) -> Result<Vec<UnconfirmedPlacement>, sqlx::Error> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(list_sql(lost)))
        .bind(host_id)
        .fetch_all(connection)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| UnconfirmedPlacement {
            placement_id: row.get("id"),
            runner_id: row.get("runner_id"),
            runner_name: row.get("runner_name"),
            pool_id: row.get("pool_id"),
            pool_name: row.get("pool_name"),
            since: row.get("updated_at"),
            command: row
                .get::<Option<String>, _>("kind")
                .map(|kind| UnansweredCommand {
                    kind,
                    issued_at: row.get("issued_at"),
                    interrupted: row.get("interrupted"),
                }),
            repair: if row.get::<String, _>("state") == "running" {
                Repair::ReleaseLost
            } else if row.get("started") {
                Repair::Reinspect
            } else {
                Repair::Release
            },
        })
        .collect())
}

/// The agent confirmed this placement's runner started, in the host's current
/// epoch, so a later command can still reach it.
const STARTED: &str = "p.host_epoch=h.epoch AND EXISTS (SELECT 1 FROM host_commands s
    WHERE s.placement_id=p.id AND s.kind='start_runner' AND s.state='succeeded')";

/// The machine can no longer be asked about this `running` placement: it is
/// silent, or the placement is of an earlier epoch. The one term for that
/// question, shared with everything else that asks it.
const LOST: &str = concat!(
    "(p.state='running' AND ",
    crate::placement_out_of_sight!("p", "h"),
    ")"
);

/// The statement that finds the placement a repair was asked for, if it can be
/// repaired: whether its start was confirmed, and whether it is a `running`
/// one lost with its machine. Binds the placement and the host.
pub(super) fn repair_probe_sql() -> String {
    format!(
        "SELECT {STARTED} AS started,p.state='running' AS lost
           FROM workload_placements p JOIN fleet_hosts h ON h.id=p.host_id
          WHERE p.id=? AND p.host_id=? AND (p.state='uncertain' OR {LOST})"
    )
}

impl RegistryService {
    /// What the host's administrator can repair, oldest first: its
    /// unconfirmed placements, and its running ones lost with it (#422).
    pub async fn unconfirmed_placements(
        &self,
        principal: &Principal,
        host_id: HostId,
    ) -> Result<Vec<UnconfirmedPlacement>, RegistryError> {
        let user_id = require_user(principal).map_err(|_| RegistryError::Forbidden)?;
        let mut tx = self.pool.begin().await?;
        ensure_system_admin(&mut tx, user_id).await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM fleet_hosts WHERE id=? AND deleted_at IS NULL)",
        )
        .bind(host_id.to_string())
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            return Err(RegistryError::NotFound);
        }
        let placements = host_repairable(&mut tx, &host_id.to_string()).await?;
        tx.commit().await?;
        Ok(placements)
    }

    /// Settles the host's unconfirmed placements in `placements` and returns
    /// the ones it repaired, and those running ones lost with the host (#422).
    /// Placements that settled meanwhile, aren't this host's, or are running
    /// on a host that is heard from in their own epoch, are left alone.
    pub async fn repair_unconfirmed(
        &self,
        principal: &Principal,
        host_id: HostId,
        placements: &[PlacementId],
    ) -> Result<Vec<PlacementId>, RegistryError> {
        let user_id = require_user(principal).map_err(|_| RegistryError::Forbidden)?;
        let mut tx = self.begin().await?;
        let now = self.clock.now_millis();
        ensure_system_admin(&mut tx, user_id).await?;
        let mut repaired = Vec::new();
        for placement in placements {
            let id = placement.to_string();
            let found: Option<(bool, bool)> =
                sqlx::query_as(sqlx::AssertSqlSafe(repair_probe_sql()))
                    .bind(&id)
                    .bind(host_id.to_string())
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some((started, lost)) = found else {
                continue;
            };
            // Whatever was still open for it will never be answered now. For
            // a placement lost with its machine that includes a command the
            // agent had accepted or begun (a stop, a cleanup, an inspect): its
            // late answer must not move a placement that is released.
            let open = if lost {
                "('pending','delivered','accepted','running','uncertain')"
            } else {
                "('pending','delivered','uncertain')"
            };
            let cancelled: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "UPDATE host_commands SET state='cancelled'
                  WHERE placement_id=? AND state IN {open} RETURNING kind"
            )))
            .bind(&id)
            .fetch_all(&mut *tx)
            .await?;
            let repair = if started && !lost {
                sqlx::query(
                    "UPDATE workload_placements SET state='running',updated_at=? WHERE id=?",
                )
                .bind(now)
                .bind(&id)
                .execute(&mut *tx)
                .await?;
                Repair::Reinspect
            } else {
                erase_bootstrap(&mut tx, &id, now).await?;
                release(&mut tx, &id, now).await?;
                let (from, failure) = if lost {
                    (
                        "running",
                        PlacementFailure::released_with_lost_machine(&cancelled),
                    )
                } else {
                    ("uncertain", PlacementFailure::operator_released(&cancelled))
                };
                fail_placement(&mut tx, &id, Some(&[from]), &failure, Some(user_id), now).await?;
                // A lost placement is audited as the release it is.
                Repair::Release
            };
            audit_and_event(
                &mut tx,
                Some(principal),
                Some(host_id),
                "fleet.placement.repaired",
                "placement",
                &id,
                json!({"repair": repair, "cancelled": cancelled}),
                now,
            )
            .await?;
            repaired.push(*placement);
        }
        tx.commit().await?;
        Ok(repaired)
    }
}
