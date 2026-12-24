//! Renaming a machine (#459).
//!
//! A machine's name is a label for people: it is written when the machine
//! first enrolls and, after that, only here. Everything else refers to the
//! machine by its id, so a rename disturbs no work and needs no restart. The
//! agent still sends its own name with each inventory, as the label of the
//! root resource domain; that is stored with the domain and never becomes
//! the machine's name.

use serde_json::json;
use sqlx::Row as _;

use super::{
    EnrollmentInputError, RegistryError, RegistryService, audit_and_event, enrollment::HostName,
    ensure_system_admin, require_user,
};
use crate::fleet::{HostId, Principal, Revision};

/// The audit entry and fleet event a rename is recorded as.
pub(super) const HOST_RENAMED_EVENT: &str = "fleet.host.renamed";

const NAME_UNPRINTABLE: &str = "A machine name cannot contain control or invisible characters";

/// Characters that show nothing or reorder what is shown. They would let a
/// name look empty, or look the same as another machine's.
const fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
    )
}

/// A machine's name and revision after a rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamedHost {
    pub name: String,
    pub revision: i64,
}

impl RegistryService {
    /// Changes the name shown for a machine, in any lifecycle, and nothing
    /// else about it. The name is trimmed and must not be the name, in any
    /// case, of another machine that is not retired. A retired machine never
    /// returns, so its own new name is not compared. Naming the machine what
    /// it is already called changes and records nothing.
    pub async fn rename_host(
        &self,
        principal: &Principal,
        host_id: HostId,
        expected_revision: Revision,
        name: &str,
    ) -> Result<RenamedHost, RegistryError> {
        let user_id = require_user(principal).map_err(|_| RegistryError::Forbidden)?;
        let name = HostName::new(name.trim().to_owned()).map_err(|error| {
            RegistryError::HostNameRefused(match error {
                EnrollmentInputError::ControlCharacter => NAME_UNPRINTABLE,
                _ => "A machine name must have 1 to 128 characters",
            })
        })?;
        if name.as_str().chars().any(is_invisible) {
            return Err(RegistryError::HostNameRefused(NAME_UNPRINTABLE));
        }
        let mut tx = self.begin().await?;
        let now = self.clock.now_millis();
        ensure_system_admin(&mut tx, user_id).await?;
        let host = host_id.to_string();
        let Some(row) = sqlx::query(
            "SELECT name,revision,lifecycle_state FROM fleet_hosts WHERE id=? AND deleted_at IS NULL",
        )
        .bind(&host)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Err(RegistryError::NotFound);
        };
        let expected = i64::try_from(expected_revision.get())
            .map_err(|_| RegistryError::InvalidRequest("revision exceeds SQLite integer"))?;
        if row.get::<i64, _>("revision") != expected {
            return Err(RegistryError::StaleRevision);
        }
        let old: String = row.get("name");
        if old == name.as_str() {
            tx.commit().await?;
            return Ok(RenamedHost {
                name: old,
                revision: expected,
            });
        }
        if row.get::<String, _>("lifecycle_state") != "retired" {
            // Compared here: SQLite folds the case of ASCII letters only.
            let others: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM fleet_hosts
                  WHERE id<>? AND lifecycle_state<>'retired' AND deleted_at IS NULL",
            )
            .bind(&host)
            .fetch_all(&mut *tx)
            .await?;
            let wanted = name.as_str().to_lowercase();
            if others
                .iter()
                .any(|other| other.trim().to_lowercase() == wanted)
            {
                return Err(RegistryError::HostNameRefused(
                    "Another machine already has this name",
                ));
            }
        }
        let revision: i64 = sqlx::query_scalar(
            "UPDATE fleet_hosts SET name=?,revision=revision+1,updated_at=? WHERE id=?
             RETURNING revision",
        )
        .bind(name.as_str())
        .bind(now)
        .bind(&host)
        .fetch_one(&mut *tx)
        .await?;
        audit_and_event(
            &mut tx,
            Some(principal),
            Some(host_id),
            HOST_RENAMED_EVENT,
            "host",
            &host,
            json!({"from": old, "to": name.as_str()}),
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(RenamedHost {
            name: name.as_str().to_owned(),
            revision,
        })
    }
}
