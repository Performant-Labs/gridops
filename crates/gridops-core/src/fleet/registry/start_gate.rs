//! Lifting a machine's start gate early (#397).
//!
//! After [`START_GATE_FAILURES`](crate::fleet::start_health::START_GATE_FAILURES)
//! start failures in the window, admission stops choosing a machine for new
//! runners. Once an operator has fixed the cause they can lift the gate at
//! once instead of waiting out the window. The lift is recorded as one
//! audit entry and fleet event ([`START_GATE_LIFTED_EVENT`]), and
//! [`start_gate`] treats the latest lift like a successful start, so every
//! reader of the gate sees it. The lift changes nothing else about the
//! machine: not its lifecycle, not its policy revision.

use serde_json::json;

use super::{RegistryError, RegistryService, audit_and_event, ensure_system_admin, require_user};
use crate::fleet::{
    HostId, Principal,
    start_health::{START_GATE_LIFTED_EVENT, start_gate},
};

/// What a lift did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartGateLift {
    /// The machine was set aside, and now takes new runners again.
    Lifted,
    /// The machine had no gate, so nothing was changed or recorded.
    NotGated,
}

impl RegistryService {
    /// Lifts the machine's start gate now, if it has one, recording who did
    /// it and when. Only a system administrator (or their token) may do it.
    /// A machine with no gate is left as it is and nothing is recorded.
    pub async fn lift_start_gate(
        &self,
        principal: &Principal,
        host_id: HostId,
    ) -> Result<StartGateLift, RegistryError> {
        let user_id = require_user(principal).map_err(|_| RegistryError::Forbidden)?;
        let mut tx = self.begin().await?;
        let now = self.clock.now_millis();
        ensure_system_admin(&mut tx, user_id).await?;
        let host = host_id.to_string();
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM fleet_hosts WHERE id=? AND deleted_at IS NULL")
                .bind(&host)
                .fetch_optional(&mut *tx)
                .await?;
        if exists.is_none() {
            return Err(RegistryError::NotFound);
        }
        let Some(gate) = start_gate(&mut tx, &host, now).await? else {
            tx.commit().await?;
            return Ok(StartGateLift::NotGated);
        };
        audit_and_event(
            &mut tx,
            Some(principal),
            Some(host_id),
            START_GATE_LIFTED_EVENT,
            "host",
            &host,
            json!({"failures": gate.failures, "since": gate.since, "until": gate.until}),
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(StartGateLift::Lifted)
    }
}
