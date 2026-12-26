//! The fleet machines (#262): the one rule for which `fleet_hosts` rows the
//! fleet health page, its snapshots and its rollups count, and for which part
//! of a window.
//!
//! A **fleet machine** is approved, not deleted and not retired. It is the
//! page's machine set: the live half's ([`fleet_machine_now!`]: the live
//! machine list and every live concern, the disk alarm's read included), and
//! every window's (`HostInfo`: the machine table, the machine scores and
//! every windowed concern), for a window counting from its `created_at`
//! ([`HostInfo::life`]), so a machine created during the window is not
//! scored offline for the hours before it existed. A retired machine is never
//! on the page, in any window: a re-enrolled machine is a new row with its
//! own `created_at`, and its retired row stays behind.
//!
//! The fleet's components still count a machine retired during the window
//! ([`RetiredHost`]) for its time before `retired_at`: its rows already count
//! for the fleet's starts and jobs, and its budget and online minutes count
//! for the fleet's availability and capacity fit over its span
//! ([`Life::span`]), so the window's fleet totals stay right. One retired
//! before the window starts counts for nothing. A retired row without a
//! `retired_at` counts as retired since before any window.
//!
//! The machine rollup writes a row for every machine that existed during the
//! hour ([`fleet_machine_overlaps!`] on the hour, any enrollment state: a
//! revoked or deleted machine's starts before it went still count for the
//! fleet), and the speed index reads a job only when its machine is
//! approved, not deleted, and existed when the job completed
//! ([`fleet_machine_existed_at!`]).
//!
//! A machine **set aside on purpose** (#196) is one someone drained, paused or
//! put in maintenance ([`fleet_machine_set_aside!`]). It stays on the page,
//! but its availability and busy share leave that time out: [`set_aside`]
//! reads when from its events. A quarantine also pauses a machine; the server
//! did that because something is wrong, so it is never "on purpose".
//!
//! The SQL rules are macros expanding to string literals, so a query keeps
//! them in one `concat!` and stays a static string: each takes the
//! `fleet_hosts` alias, and [`fleet_machine_overlaps!`] and
//! [`fleet_machine_existed_at!`] SQL expressions (binds or columns) for the
//! time.

use sqlx::SqlitePool;

use super::{HOUR_MILLIS, HostInfo, RetiredHost};

/// SQL: `fleet_hosts` row `$alias` is approved and not deleted.
#[macro_export]
macro_rules! fleet_machine_approved {
    ($alias:literal) => {
        concat!(
            $alias,
            ".enrollment_state='approved' AND ",
            $alias,
            ".deleted_at IS NULL"
        )
    };
}

/// SQL: `fleet_hosts` row `$alias` is a fleet machine now: approved, not
/// deleted and not retired.
#[macro_export]
macro_rules! fleet_machine_now {
    ($alias:literal) => {
        concat!(
            $crate::fleet_machine_approved!($alias),
            " AND ",
            $alias,
            ".lifecycle_state!='retired'"
        )
    };
}

/// SQL: the life of `fleet_hosts` row `$alias` overlaps `[$from, $to)`:
/// created before `$to`, and not retired, or retired after `$from`. A
/// retired row without a `retired_at` never overlaps.
#[macro_export]
macro_rules! fleet_machine_overlaps {
    ($alias:literal, $from:literal, $to:literal) => {
        concat!(
            "(",
            $alias,
            ".created_at<",
            $to,
            " AND (",
            $alias,
            ".lifecycle_state!='retired' OR ",
            $alias,
            ".retired_at>",
            $from,
            "))"
        )
    };
}

/// SQL: `fleet_hosts` row `$alias` existed at `$at`: created at or before
/// it, and not retired, or retired after it.
#[macro_export]
macro_rules! fleet_machine_existed_at {
    ($alias:literal, $at:literal) => {
        concat!(
            "(",
            $alias,
            ".created_at<=",
            $at,
            " AND (",
            $alias,
            ".lifecycle_state!='retired' OR ",
            $alias,
            ".retired_at>",
            $at,
            "))"
        )
    };
}

/// SQL: someone set `fleet_hosts` row `$alias` aside on purpose: it is
/// drained, paused or in maintenance, and not quarantined.
#[macro_export]
macro_rules! fleet_machine_set_aside {
    ($alias:literal) => {
        concat!(
            "(",
            $alias,
            ".lifecycle_state IN ('draining','paused','maintenance') AND ",
            $alias,
            ".integrity_state!='quarantined')"
        )
    };
}

/// When machine `host_id` was set aside on purpose in `[from, to)`, oldest
/// first, from its events: the last one before `from`, and every one since
/// (`fleet_events_host_kind_time_idx`). A lifecycle change says so itself; an
/// approval leaves the machine paused until someone activates it; a session
/// conflict or a revoked credential quarantines it, which is a fault. Before
/// its first event of all a machine waits for its activation too. One set
/// aside by its last event but not `aside_now` is not set aside from it on.
///
/// # Errors
/// The read failed.
pub async fn set_aside(
    db: &SqlitePool,
    host_id: &str,
    created_at: i64,
    aside_now: bool,
    from: i64,
    to: i64,
) -> sqlx::Result<Vec<(i64, i64)>> {
    let events: Vec<(i64, Option<String>)> = sqlx::query_as(
        "WITH changes AS (
           SELECT created_at,cursor,
                  CASE kind WHEN 'fleet.host.lifecycle_changed'
                              THEN json_extract(detail_json,'$.lifecycle')
                            WHEN 'fleet.host.approved' THEN 'paused'
                            ELSE 'quarantined' END AS lifecycle
             FROM fleet_events
            WHERE host_id=?1 AND created_at<?3
              AND kind IN ('fleet.host.lifecycle_changed','fleet.host.approved',
                           'fleet.observation.session_conflict','fleet.credential.revoked'))
         SELECT created_at,lifecycle FROM changes
          WHERE created_at>=COALESCE((SELECT MAX(created_at) FROM changes WHERE created_at<=?2),?2)
          ORDER BY created_at,cursor",
    )
    .bind(host_id)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?;
    let changes: Vec<(i64, bool)> = events
        .into_iter()
        .map(|(at, lifecycle)| {
            let aside = matches!(
                lifecycle.as_deref(),
                Some("draining" | "paused" | "maintenance")
            );
            (at, aside)
        })
        .collect();
    Ok(aside_spans(&changes, created_at, aside_now, from, to))
}

/// The spans of [`set_aside`], from the changes `(at, set aside)` in order.
fn aside_spans(
    changes: &[(i64, bool)],
    created_at: i64,
    aside_now: bool,
    from: i64,
    to: i64,
) -> Vec<(i64, i64)> {
    let mut spans = Vec::new();
    // No change at or before `from`: it had not been activated yet. A machine
    // in use without any event says nothing about when it was.
    let waiting = changes.first().map_or(aside_now, |&(at, _)| at > from);
    let mut since = waiting.then_some(created_at);
    for &(at, aside) in changes {
        match (since, aside) {
            (None, true) => since = Some(at),
            (Some(start), false) => {
                spans.push((start, at));
                since = None;
            }
            _ => {}
        }
    }
    if let Some(start) = since.filter(|_| aside_now) {
        spans.push((start, to));
    }
    spans.retain_mut(|span| {
        *span = (span.0.max(from), span.1.min(to));
        span.0 < span.1
    });
    spans
}

/// When a machine lived: from `created_at` until `retired_at`, each `None`
/// for no bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Life {
    pub created_at: Option<i64>,
    pub retired_at: Option<i64>,
}

impl Life {
    /// The part of `[from, to)` the machine lived in. Empty (`start >= end`)
    /// when it did not exist then.
    #[must_use]
    pub fn span(self, from: i64, to: i64) -> (i64, i64) {
        (
            self.created_at.map_or(from, |created| from.max(created)),
            self.retired_at.map_or(to, |retired| to.min(retired)),
        )
    }

    /// Whether the hour starting at `hour` holds some of the machine's life,
    /// so its rows of that hour count.
    #[must_use]
    pub fn counts_hour(self, hour: i64) -> bool {
        let (start, end) = self.span(hour, hour + HOUR_MILLIS);
        start < end
    }
}

impl HostInfo {
    /// A page machine's life: from its creation on (it is never retired).
    #[must_use]
    pub const fn life(&self) -> Life {
        Life {
            created_at: self.created_at,
            retired_at: None,
        }
    }
}

impl RetiredHost {
    /// A retired machine's life: from its creation until its retirement.
    #[must_use]
    pub const fn life(&self) -> Life {
        Life {
            created_at: self.created_at,
            retired_at: Some(self.retired_at),
        }
    }
}

#[cfg(test)]
mod tests {
    //! #262: the rule on its own, against real rows (the SQL) and in memory
    //! (the span).

    use anyhow::Result;

    use super::{HOUR_MILLIS, Life, aside_spans, set_aside};
    use crate::connect_database_path;

    const T: i64 = 1_800_000_000_000;

    fn info(created_at: Option<i64>, retired_at: Option<i64>) -> Life {
        Life {
            created_at,
            retired_at,
        }
    }

    #[test]
    fn a_machine_is_set_aside_from_each_drain_to_the_next_activation() {
        let spans = |changes: &[(i64, bool)], created, aside_now| {
            aside_spans(changes, created, aside_now, 100, 200)
        };
        assert_eq!(spans(&[], 1, false), [], "never touched");
        assert_eq!(
            spans(&[(50, true), (120, false), (150, true)], 1, true),
            [(100, 120), (150, 200)],
            "drained before the window, back, and drained again until now"
        );
        assert_eq!(
            spans(
                &[(90, false), (120, true), (130, true), (140, false)],
                1,
                false
            ),
            [(120, 140)],
            "drained, then in maintenance: one span"
        );
        assert_eq!(
            spans(&[(130, false)], 110, false),
            [(110, 130)],
            "approved, then activated"
        );
        assert_eq!(
            spans(&[(130, false)], 1, false),
            [(100, 130)],
            "created before the window, activated in it"
        );
        assert_eq!(spans(&[], 1, true), [(100, 200)], "never activated");
        assert_eq!(spans(&[], 110, true), [(110, 200)], "not activated yet");
        assert_eq!(
            spans(&[(90, false), (150, true)], 1, false),
            [],
            "no longer set aside, and no event says since when"
        );
    }

    #[tokio::test]
    async fn set_aside_reads_the_machine_s_own_lifecycle_events() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = connect_database_path(&dir.path().join("aside.sqlite")).await?;
        for id in ["h", "other"] {
            sqlx::query(
                "INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,created_at,updated_at)
                 VALUES (?,?,'linux','x64','approved','active','verified',1,1)",
            )
            .bind(id)
            .bind(id)
            .execute(&db)
            .await?;
        }
        for (n, (host, kind, at, lifecycle)) in [
            ("h", "fleet.host.lifecycle_changed", T - 9, "active"),
            ("h", "fleet.host.lifecycle_changed", T - 5, "draining"),
            ("h", "fleet.host.lifecycle_changed", T + 10, "active"),
            ("h", "fleet.host.lifecycle_changed", T + 20, "maintenance"),
            ("h", "fleet.host.renamed", T + 25, "active"),
            ("other", "fleet.host.lifecycle_changed", T - 30, "active"),
            ("other", "fleet.host.lifecycle_changed", T + 10, "draining"),
            ("other", "fleet.observation.session_conflict", T + 20, ""),
            ("other", "fleet.host.approved", T + 40, ""),
            ("other", "fleet.host.lifecycle_changed", T + 50, "active"),
        ]
        .into_iter()
        .enumerate()
        {
            sqlx::query(
                "INSERT INTO fleet_events (id,host_id,kind,detail_json,created_at) VALUES (?,?,?,?,?)",
            )
            .bind(format!("e-{n}"))
            .bind(host)
            .bind(kind)
            .bind(format!(r#"{{"lifecycle":"{lifecycle}"}}"#))
            .bind(at)
            .execute(&db)
            .await?;
        }
        assert_eq!(
            set_aside(&db, "h", 1, true, T, T + 100).await?,
            [(T, T + 10), (T + 20, T + 100)]
        );
        assert_eq!(
            set_aside(&db, "other", 1, false, T, T + 100).await?,
            [(T + 10, T + 20), (T + 40, T + 50)],
            "drained, quarantined (a fault), approved again, activated"
        );
        Ok(())
    }

    #[test]
    fn a_span_runs_from_creation_to_retirement_inside_the_range() {
        let range = (T, T + 4 * HOUR_MILLIS);
        assert_eq!(info(None, None).span(range.0, range.1), range);
        assert_eq!(info(Some(1), None).span(range.0, range.1), range);
        assert_eq!(
            info(Some(T + HOUR_MILLIS), Some(T + 2 * HOUR_MILLIS)).span(range.0, range.1),
            (T + HOUR_MILLIS, T + 2 * HOUR_MILLIS)
        );
        let (start, end) = info(Some(1), Some(T - 1)).span(range.0, range.1);
        assert!(start >= end, "retired before the range: empty");
    }

    #[test]
    fn an_hour_counts_when_it_holds_some_of_the_machine_s_life() {
        let created = T + 20 * 60_000;
        let retired = T + 2 * HOUR_MILLIS + 60_000;
        let host = info(Some(created), Some(retired));
        assert!(!host.counts_hour(T - HOUR_MILLIS), "before it was created");
        assert!(host.counts_hour(T), "created 20 minutes in");
        assert!(host.counts_hour(T + 2 * HOUR_MILLIS), "retired a minute in");
        assert!(
            !host.counts_hour(T + 3 * HOUR_MILLIS),
            "after it was retired"
        );
    }

    /// Each SQL rule against the kinds of row a re-enrolled fleet has:
    /// active, new, retired (with and without a `retired_at`), pending and
    /// deleted.
    #[tokio::test]
    async fn the_sql_rules_pick_the_rows_the_design_names() -> Result<()> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-machines-")
            .tempdir()?;
        let db = connect_database_path(&directory.path().join("db.sqlite")).await?;
        for (id, enrollment, lifecycle, created, retired, deleted) in [
            ("active", "approved", "active", 1, None, None),
            ("new", "approved", "active", T, None, None),
            ("retired", "approved", "retired", 1, Some(T), None),
            ("retired-unknown", "approved", "retired", 1, None, None),
            ("pending", "pending", "paused", 1, None, None),
            ("deleted", "revoked", "retired", 1, Some(T), Some(T)),
        ] {
            sqlx::query(
                "INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,created_at,updated_at,retired_at,deleted_at)
                 VALUES (?,?,'linux','x64',?,?,'verified',?,1,?,?)",
            )
            .bind(id)
            .bind(id)
            .bind(enrollment)
            .bind(lifecycle)
            .bind(created)
            .bind(retired)
            .bind(deleted)
            .execute(&db)
            .await?;
        }
        let now: Vec<String> = sqlx::query_scalar(concat!(
            "SELECT id FROM fleet_hosts fh WHERE ",
            fleet_machine_now!("fh"),
            " ORDER BY id"
        ))
        .fetch_all(&db)
        .await?;
        assert_eq!(now, ["active", "new"], "approved, not deleted, not retired");
        let approved: Vec<String> = sqlx::query_scalar(concat!(
            "SELECT id FROM fleet_hosts fh WHERE ",
            fleet_machine_approved!("fh"),
            " ORDER BY id"
        ))
        .fetch_all(&db)
        .await?;
        assert_eq!(approved, ["active", "new", "retired", "retired-unknown"]);
        let window = |from: i64, to: i64| {
            sqlx::query_scalar::<_, String>(concat!(
                "SELECT id FROM fleet_hosts fh WHERE ",
                fleet_machine_approved!("fh"),
                " AND ",
                fleet_machine_overlaps!("fh", "?1", "?2"),
                " ORDER BY id"
            ))
            .bind(from)
            .bind(to)
            .fetch_all(&db)
        };
        // A window ending at T: the retired row still lived in it, the row
        // created at T did not exist yet.
        assert_eq!(window(T - HOUR_MILLIS, T).await?, ["active", "retired"]);
        // A window starting at T: the retired row is gone, the new one is in.
        assert_eq!(window(T, T + HOUR_MILLIS).await?, ["active", "new"]);
        // The rollup's rows: every row that existed in the hour, any state.
        let rolled: Vec<String> = sqlx::query_scalar(concat!(
            "SELECT id FROM fleet_hosts fh WHERE ",
            fleet_machine_overlaps!("fh", "?1", "?2"),
            " ORDER BY id"
        ))
        .bind(T - HOUR_MILLIS)
        .bind(T)
        .fetch_all(&db)
        .await?;
        assert_eq!(rolled, ["active", "deleted", "pending", "retired"]);
        let at_t: Vec<String> = sqlx::query_scalar(concat!(
            "SELECT id FROM fleet_hosts fh WHERE ",
            fleet_machine_existed_at!("fh", "?1"),
            " ORDER BY id"
        ))
        .bind(T)
        .fetch_all(&db)
        .await?;
        assert_eq!(
            at_t,
            ["active", "new", "pending"],
            "at T: retired at T is gone, created at T is there"
        );
        db.close().await;
        directory.close()?;
        Ok(())
    }

    /// The live half's machine list (`host_live_reads`, which every live
    /// concern iterates) leaves out a re-enrolled machine's retired row and
    /// a revoked machine, and keeps the active row of the same name.
    #[tokio::test]
    async fn the_live_machine_list_leaves_out_retired_and_revoked_rows() -> Result<()> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-machines-live-")
            .tempdir()?;
        let db = connect_database_path(&directory.path().join("db.sqlite")).await?;
        let fleet = crate::fleet_health::testdata::seed_fleet(&db).await?;
        let host_c = fleet.host("host-c")?.id.clone();
        let host_e = fleet.host("host-e")?.id.clone();
        // host-c's row was retired when it re-enrolled; host-e was revoked.
        sqlx::query("UPDATE fleet_hosts SET lifecycle_state='retired',retired_at=? WHERE id=?")
            .bind(T)
            .bind(&host_c)
            .execute(&db)
            .await?;
        sqlx::query(
            "UPDATE fleet_hosts SET enrollment_state='revoked',lifecycle_state='retired',
                    retired_at=?1 WHERE id=?2",
        )
        .bind(T)
        .bind(&host_e)
        .execute(&db)
        .await?;
        let names: Vec<String> = crate::fleet::registry::host_live_reads(&db, T + HOUR_MILLIS)
            .await?
            .into_iter()
            .map(|read| read.name.as_str().to_owned())
            .collect();
        let mut expected: Vec<String> = fleet
            .hosts
            .iter()
            .filter(|host| host.id != host_c && host.id != host_e)
            .map(|host| host.name.clone())
            .collect();
        expected.sort_by_key(|name| {
            fleet
                .hosts
                .iter()
                .find(|host| &host.name == name)
                .map(|host| host.id.clone())
        });
        assert_eq!(names, expected);
        db.close().await;
        directory.close()?;
        Ok(())
    }
}
