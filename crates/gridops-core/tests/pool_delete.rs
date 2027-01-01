//! Deleting a runner pool with a long history must not lock the database
//! (#402). In production one deletion held `SQLite`'s write lock for minutes,
//! in one transaction whose foreign-key checks read every event and command
//! of the pool's machine once per deleted placement; every other writer
//! failed at its `busy_timeout`.
//!
//! These run on real files in WAL mode opened by `connect_database_path`,
//! with foreign keys on. What a deletion costs is measured inside `SQLite`
//! through its hooks (rows removed and virtual-machine steps per committed
//! transaction), so the bounds do not depend on the machine's speed; only
//! the writer's wait is a time.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use gridops_core::{
    connect_database_path,
    fleet::targets::{PoolDeletion, delete_pool, mark_pool_deleting},
    now_millis,
};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteOperation, UpdateHookResult},
};
use tokio::sync::watch;

#[path = "support/pool_history.rs"]
mod pool_history;
use pool_history::{HOST, History, live_placement, pool_rows, seed_live_workload, seed_pool};

const POOL: &str = "doomed";
/// Another pool, whose placements ran on the same machine.
const OTHER: &str = "kept";

/// The most rows one transaction of a deletion may remove, whatever the
/// history: a few batches' worth of `retention::BATCH_SIZE`.
const MAX_ROWS_PER_TRANSACTION: u64 = 2_000;

/// A pool whose deletion takes many batches. The first placement alone has
/// more events than a transaction may remove.
const LONG: History = History {
    placements: 1_500,
    pool_events: 3_000,
    first_placement_events: 2_500,
};
/// A pool as the one in the issue: six placements.
const SMALL: History = History {
    placements: 6,
    pool_events: 20,
    first_placement_events: 0,
};

/// The machine's own events, and as many commands, that no pool's deletion
/// may read.
const HOST_ROWS: i64 = 30_000;

struct Db {
    pool: SqlitePool,
    path: PathBuf,
    /// Removed on drop, after everything that uses it.
    directory: tempfile::TempDir,
}

impl Db {
    /// A migrated database whose one machine has run `history` for [`POOL`],
    /// being deleted, and a small history for [`OTHER`].
    async fn new(history: History) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-pool-delete-")
            .tempdir()?;
        let path = directory.path().join("db.sqlite");
        let pool = connect_database_path(&path).await?;
        pool_history::seed_host(&pool).await?;
        seed_pool(&pool, POOL, history, true).await?;
        seed_pool(&pool, OTHER, SMALL, false).await?;
        Ok(Self {
            pool,
            path,
            directory,
        })
    }

    /// Every table of [`POOL`] is empty, [`OTHER`] is as `other` says, and no
    /// foreign key is left dangling.
    async fn assert_only_the_pool_is_gone(&self, other: &[(&str, i64)]) -> Result<()> {
        for (table, rows) in pool_rows(&self.pool, POOL).await? {
            assert_eq!(rows, 0, "{table} kept rows of the deleted pool");
        }
        assert_eq!(
            pool_rows(&self.pool, OTHER).await?,
            other,
            "another pool's rows on the same machine changed"
        );
        assert!(
            sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(&self.pool)
                .await?
                .is_empty(),
            "a deleted row is still referenced"
        );
        Ok(())
    }

    async fn close(self) -> Result<()> {
        self.pool.close().await;
        self.directory.close()?;
        Ok(())
    }
}

/// What one committed transaction did: the rows it deleted, by table (the
/// cascades of its deletes included), and the `SQLite` steps it took.
#[derive(Clone, Debug, Default)]
struct Transaction {
    deleted: BTreeMap<String, u64>,
    steps: u64,
}

impl Transaction {
    fn rows(&self) -> u64 {
        self.deleted.values().sum()
    }
}

/// Records every transaction that deletes rows through one pool.
struct Meter {
    committed: Arc<Mutex<Vec<Transaction>>>,
    /// How many are in `committed`, for a test that acts between batches.
    batches: watch::Receiver<usize>,
}

/// Steps between two calls of the progress handler: what a statement's
/// count may be short by.
const STEP: i32 = 100;

impl Meter {
    /// Watches every connection `pool` can have.
    async fn on(pool: &SqlitePool) -> Result<Self> {
        let committed = Arc::new(Mutex::new(Vec::new()));
        let (count, batches) = watch::channel(0);
        let count = Arc::new(count);
        let mut connections = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            connections.push(pool.acquire().await?);
        }
        for connection in &mut connections {
            let open = Arc::new(Mutex::new(Transaction::default()));
            let mut handle = connection.lock_handle().await?;
            let running = Arc::clone(&open);
            handle.set_progress_handler(STEP, move || {
                lock(&running).steps += u64::from(STEP.unsigned_abs());
                true
            });
            let deleting = Arc::clone(&open);
            handle.set_update_hook(move |change: UpdateHookResult<'_>| {
                if change.operation == SqliteOperation::Delete && change.database == "main" {
                    *lock(&deleting)
                        .deleted
                        .entry(change.table.to_owned())
                        .or_default() += 1;
                }
            });
            let ending = Arc::clone(&open);
            let (committed, count) = (Arc::clone(&committed), Arc::clone(&count));
            handle.set_commit_hook(move || {
                let transaction = std::mem::take(&mut *lock(&ending));
                if transaction.rows() > 0 {
                    let mut committed = lock(&committed);
                    committed.push(transaction);
                    count.send_replace(committed.len());
                }
                true
            });
            handle.set_rollback_hook(move || *lock(&open) = Transaction::default());
        }
        Ok(Self { committed, batches })
    }

    fn transactions(&self) -> Vec<Transaction> {
        lock(&self.committed).clone()
    }

    /// Returns once two transactions that deleted rows have committed.
    async fn two_batches(&self) -> Result<()> {
        self.batches.clone().wait_for(|count| *count >= 2).await?;
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The rows of `table` in what [`pool_rows`] answered.
fn rows_of(rows: &[(&str, i64)], table: &str) -> i64 {
    rows.iter()
        .find(|(name, _)| *name == table)
        .map_or(0, |(_, rows)| *rows)
}

/// The tables whose rows a pool's deletion names in its statements. What
/// their cascades delete is read from the schema.
const DELETED_FROM: [&str; 13] = [
    "host_command_attempts",
    "host_command_results",
    "host_commands",
    "fleet_events",
    "fleet_bootstrap_material",
    "capacity_allocations",
    "adoption_operations",
    "workload_placements",
    "workload_intents",
    "profile_ci_targets",
    "profile_host_selectors",
    "pool_execution_profiles",
    "runner_pools",
];

/// Columns whose value one pool's rows share with other pools' (the machine,
/// its backend, the repository) or with everything (generation 1). A lookup
/// by these alone reads history that is not the deleted row's.
const SHARED_COLUMNS: [&str; 5] = [
    "host_id",
    "backend_id",
    "host_epoch",
    "target_id",
    "generation",
];

struct ForeignKey {
    child: String,
    parent: String,
    columns: Vec<String>,
    on_delete: String,
}

/// Every foreign key of the schema, composite keys as one.
async fn foreign_keys(db: &SqlitePool) -> Result<Vec<ForeignKey>> {
    let rows: Vec<(String, i64, String, String, String)> = sqlx::query_as(
        "SELECT t.name,f.id,f.\"table\",f.\"from\",f.on_delete
           FROM sqlite_master t JOIN pragma_foreign_key_list(t.name) f
          WHERE t.type='table' ORDER BY t.name,f.id,f.seq",
    )
    .fetch_all(db)
    .await?;
    let mut keys: BTreeMap<(String, i64), ForeignKey> = BTreeMap::new();
    for (child, id, parent, column, on_delete) in rows {
        keys.entry((child.clone(), id))
            .or_insert_with(|| ForeignKey {
                child,
                parent,
                columns: Vec::new(),
                on_delete,
            })
            .columns
            .push(column);
    }
    Ok(keys.into_values().collect())
}

/// The columns a plan line compares for equality: `(a=? AND b=?)`.
fn searched_columns(plan: &str) -> BTreeSet<&str> {
    plan.rsplit_once('(')
        .map(|(_, terms)| {
            terms
                .trim_end_matches(')')
                .split(" AND ")
                .filter_map(|term| term.strip_suffix("=?"))
                .collect()
        })
        .unwrap_or_default()
}

/// For each row a deletion removes, `SQLite` looks for rows that still
/// reference it, through every foreign key into that table. Each lookup must
/// find them by the deleted row, not by reading the child table or all its
/// machine's rows. The keys come from the schema, so one added later without
/// an index fails here.
#[tokio::test]
async fn every_foreign_key_check_of_a_pool_deletion_is_an_index_lookup_of_the_deleted_row()
-> Result<()> {
    let db = Db::new(SMALL).await?;
    let keys = foreign_keys(&db.pool).await?;
    let mut deleted_from: BTreeSet<String> = DELETED_FROM.map(str::to_owned).into();
    loop {
        let cascades: Vec<String> = keys
            .iter()
            .filter(|key| key.on_delete == "CASCADE" && deleted_from.contains(&key.parent))
            .map(|key| key.child.clone())
            .filter(|child| !deleted_from.contains(child))
            .collect();
        if cascades.is_empty() {
            break;
        }
        deleted_from.extend(cascades);
    }
    assert!(
        ["runners", "runner_events", "capacity_samples"]
            .iter()
            .all(|table| deleted_from.contains(*table)),
        "the pool row's cascades were not followed: {deleted_from:?}"
    );

    let mut wide = Vec::new();
    let mut checked = 0;
    for key in keys.iter().filter(|key| deleted_from.contains(&key.parent)) {
        let terms: Vec<String> = key
            .columns
            .iter()
            .map(|column| format!("{column}=?"))
            .collect();
        // Names come exclusively from SQLite's schema, never request input.
        let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN SELECT 1 FROM {} WHERE {}",
            key.child,
            terms.join(" AND ")
        )))
        .fetch_all(&db.pool)
        .await?;
        checked += 1;
        for (.., detail) in plan {
            let by_the_row = detail.starts_with("SEARCH")
                && searched_columns(&detail)
                    .iter()
                    .any(|column| !SHARED_COLUMNS.contains(column));
            if !by_the_row {
                wide.push(format!(
                    "{} -> {}({}): {detail}",
                    key.parent,
                    key.child,
                    key.columns.join(",")
                ));
            }
        }
    }
    assert!(checked > 30, "only {checked} foreign keys were found");
    assert!(
        wide.is_empty(),
        "foreign-key checks that read more than the deleted row's children:\n{}",
        wide.join("\n")
    );
    db.close().await
}

/// The issue's case: six placements on a machine with a long history of its
/// own. Deleting them must cost what those six cost. A transaction that
/// reads all the machine's events or commands even once goes over the limit.
#[tokio::test]
async fn deleting_a_small_pool_does_not_read_its_machines_history() -> Result<()> {
    const MAX_STEPS_PER_TRANSACTION: u64 = 50_000;
    let db = Db::new(SMALL).await?;
    pool_history::seed_host_history(&db.pool, HOST_ROWS).await?;
    let other = pool_rows(&db.pool, OTHER).await?;
    let meter = Meter::on(&db.pool).await?;

    assert!(delete_pool(&db.pool, POOL).await?);

    let longest = meter
        .transactions()
        .into_iter()
        .max_by_key(|transaction| transaction.steps)
        .unwrap_or_default();
    assert!(
        longest.steps <= MAX_STEPS_PER_TRANSACTION,
        "one transaction took {} SQLite steps to delete {} rows: {:?}",
        longest.steps,
        longest.rows(),
        longest.deleted
    );
    db.assert_only_the_pool_is_gone(&other).await?;
    let host_rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM fleet_events WHERE placement_id IS NULL),
                (SELECT COUNT(*) FROM host_commands WHERE placement_id IS NULL)",
    )
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(host_rows, (HOST_ROWS, HOST_ROWS), "the machine's own rows");
    db.close().await
}

/// A long history goes in transactions bounded by rows, what the pool row
/// would cascade to included, however many rows one placement has. The pool
/// row goes in the last of them.
#[tokio::test]
async fn a_long_history_is_deleted_in_bounded_transactions_with_the_pool_row_last() -> Result<()> {
    let db = Db::new(LONG).await?;
    let other = pool_rows(&db.pool, OTHER).await?;
    let meter = Meter::on(&db.pool).await?;

    assert!(delete_pool(&db.pool, POOL).await?);

    let transactions = meter.transactions();
    let largest = transactions
        .iter()
        .max_by_key(|transaction| transaction.rows())
        .cloned()
        .unwrap_or_default();
    assert!(
        largest.rows() <= MAX_ROWS_PER_TRANSACTION,
        "one of {} transactions removed {} rows: {:?}",
        transactions.len(),
        largest.rows(),
        largest.deleted
    );
    let with_the_pool: Vec<usize> = transactions
        .iter()
        .enumerate()
        .filter(|(_, transaction)| transaction.deleted.contains_key("runner_pools"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        with_the_pool,
        [transactions.len() - 1],
        "the pool row goes in the last transaction"
    );
    db.assert_only_the_pool_is_gone(&other).await?;
    db.close().await
}

/// While a long history is deleted, another process's connection keeps
/// writing: every write succeeds, and none waits near `busy_timeout` (5 s).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_connection_keeps_writing_while_a_long_history_is_deleted() -> Result<()> {
    const LONGEST_WAIT: Duration = Duration::from_secs(1);
    let db = Db::new(LONG).await?;
    pool_history::seed_host_history(&db.pool, HOST_ROWS).await?;
    let writer = connect_database_path(&db.path).await?;
    let (done, stopped) = watch::channel(false);
    let writing = tokio::spawn(async move {
        let mut waits = Vec::new();
        while !*stopped.borrow() {
            let started = Instant::now();
            let written = sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=? WHERE id=?")
                .bind(now_millis())
                .bind(HOST)
                .execute(&writer)
                .await
                .map_err(|error| error.to_string());
            waits.push((started.elapsed(), written.err()));
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        writer.close().await;
        waits
    });
    // The writer is under way before the deletion starts.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let deleted = delete_pool(&db.pool, POOL).await;
    done.send_replace(true);
    let waits = writing.await?;

    let failed: Vec<&String> = waits
        .iter()
        .filter_map(|(_, error)| error.as_ref())
        .collect();
    let longest = waits
        .iter()
        .map(|(wait, _)| *wait)
        .max()
        .unwrap_or_default();
    assert!(
        failed.is_empty() && longest < LONGEST_WAIT,
        "of {} writes during the deletion {} failed ({:?}), and the longest took {longest:?}",
        waits.len(),
        failed.len(),
        failed.first()
    );
    assert!(waits.len() > 10, "only {} writes were tried", waits.len());
    assert!(deleted?);
    db.close().await
}

/// A deletion dropped between two batches (its client went away, or the
/// process ended) keeps what it had deleted and leaves the pool `deleting`.
/// Asking again finishes it, deleting only what was left.
#[tokio::test]
async fn an_interrupted_deletion_keeps_its_progress_and_a_new_one_finishes_it() -> Result<()> {
    let db = Db::new(LONG).await?;
    let before = pool_rows(&db.pool, POOL).await?;
    let other = pool_rows(&db.pool, OTHER).await?;
    let meter = Meter::on(&db.pool).await?;
    tokio::select! {
        ended = delete_pool(&db.pool, POOL) => bail!(
            "the deletion ended ({ended:?}) in {} transaction(s), so there was no point between batches to interrupt it at",
            meter.transactions().len()
        ),
        batches = meter.two_batches() => batches?,
    }
    // Whatever was still running is rolled back once this has the write lock.
    db.pool
        .begin_with("BEGIN IMMEDIATE")
        .await?
        .rollback()
        .await?;

    let left = pool_rows(&db.pool, POOL).await?;
    let total = |rows: &[(&str, i64)]| rows.iter().map(|(_, rows)| *rows).sum::<i64>();
    assert!(
        total(&left) < total(&before),
        "nothing deleted before the interruption was kept: {left:?}"
    );
    assert_eq!(rows_of(&left, "runner_pools"), 1, "the pool row goes last");
    let state: (String, bool) = sqlx::query_as("SELECT state,paused FROM runner_pools WHERE id=?")
        .bind(POOL)
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(state, ("deleting".to_owned(), true));

    let first = meter.transactions().len();
    assert!(delete_pool(&db.pool, POOL).await?);

    let mut again: BTreeMap<String, i64> = BTreeMap::new();
    for transaction in &meter.transactions()[first..] {
        for (table, rows) in &transaction.deleted {
            *again.entry(table.clone()).or_default() += i64::try_from(*rows)?;
        }
    }
    for (table, rows) in &left {
        assert_eq!(
            again.get(*table).copied().unwrap_or_default(),
            *rows,
            "the second deletion deletes exactly the rows of {table} that were left"
        );
    }
    db.assert_only_the_pool_is_gone(&other).await?;
    db.close().await
}

/// Two deletions of one pool at once, each on its own connections, as two
/// requests are: both answer that the pool is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_deletions_of_one_pool_at_once_both_end_cleanly() -> Result<()> {
    let db = Db::new(LONG).await?;
    pool_history::seed_host_history(&db.pool, HOST_ROWS).await?;
    let other = pool_rows(&db.pool, OTHER).await?;
    let second = connect_database_path(&db.path).await?;

    let (one, two) = tokio::join!(delete_pool(&db.pool, POOL), delete_pool(&second, POOL));

    assert!(
        matches!((&one, &two), (Ok(true), Ok(true))),
        "one deletion ended with {one:?}, the other with {two:?}"
    );
    second.close().await;
    db.assert_only_the_pool_is_gone(&other).await?;
    db.close().await
}

/// A workload that turns up on a machine while the pool is being deleted
/// stops the deletion: it is refused, and that workload keeps its rows. Once
/// it has ended, asking again finishes the deletion.
#[tokio::test]
async fn a_workload_that_appears_during_a_deletion_stops_it() -> Result<()> {
    let db = Db::new(LONG).await?;
    let other = pool_rows(&db.pool, OTHER).await?;
    let meter = Meter::on(&db.pool).await?;
    let admission = connect_database_path(&db.path).await?;
    let connections = db.pool.clone();
    let mut deletion = std::pin::pin!(delete_pool(&connections, POOL));
    tokio::select! {
        ended = &mut deletion => bail!(
            "the deletion ended ({ended:?}) in {} transaction(s), without looking for live workloads again",
            meter.transactions().len()
        ),
        batches = meter.two_batches() => batches?,
    }
    let (deleted, admitted) = tokio::join!(&mut deletion, seed_live_workload(&admission, POOL));
    admitted?;
    assert!(!deleted?, "a pool with a live workload was deleted");

    assert_eq!(
        mark_pool_deleting(&db.pool, POOL).await?,
        PoolDeletion::StillRunning
    );
    let live: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM workload_placements WHERE id=?1),
                (SELECT COUNT(*) FROM workload_intents i JOIN workload_placements p ON p.intent_id=i.id WHERE p.id=?1),
                (SELECT COUNT(*) FROM capacity_allocations WHERE placement_id=?1),
                (SELECT COUNT(*) FROM pool_execution_profiles WHERE pool_id=?2)",
    )
    .bind(live_placement(POOL))
    .bind(POOL)
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(live, (1, 1, 1, 1), "the live workload's rows");

    sqlx::query(
        "UPDATE workload_placements SET state='cleaned',local_absence_proven_at=4,delayed_starts_excluded_at=4 WHERE id=?",
    )
    .bind(live_placement(POOL))
    .execute(&admission)
    .await?;
    sqlx::query(
        "UPDATE capacity_allocations SET state='released',released_at=4 WHERE placement_id=?",
    )
    .bind(live_placement(POOL))
    .execute(&admission)
    .await?;
    admission.close().await;
    assert!(delete_pool(&db.pool, POOL).await?);
    db.assert_only_the_pool_is_gone(&other).await?;
    db.close().await
}

/// A pool that waited for room on a machine (#477) is deleted like any other. Its wait goes
/// with it, and the other pools' waits stay.
#[tokio::test]
async fn a_pool_that_waits_for_room_is_deleted_with_its_wait() -> Result<()> {
    let db = Db::new(SMALL).await?;
    let waits: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='fleet_room_waits')",
    )
    .fetch_one(&db.pool)
    .await?;
    assert!(waits, "the waits for room are recorded");
    for pool in [POOL, OTHER] {
        sqlx::query(
            "INSERT INTO fleet_room_waits (profile_id,pool_id,waiting_since,seen_at,held_host_id)
             VALUES (?1 || '-profile',?1,1,1,?2)",
        )
        .bind(pool)
        .bind(HOST)
        .execute(&db.pool)
        .await?;
    }
    let other = pool_rows(&db.pool, OTHER).await?;
    assert!(delete_pool(&db.pool, POOL).await?);
    db.assert_only_the_pool_is_gone(&other).await?;
    let left: Vec<String> = sqlx::query_scalar("SELECT pool_id FROM fleet_room_waits")
        .fetch_all(&db.pool)
        .await?;
    assert_eq!(left, [OTHER]);
    db.close().await
}

/// A deletion's live check narrows its search by state before it asks the one
/// list of finished states every liveness check shares, so the narrowing must
/// not skip a live one: with its capacity released, a placement counts as live
/// in every state the schema allows except those three.
#[tokio::test]
async fn a_released_placement_is_live_in_every_state_but_the_finished_ones() -> Result<()> {
    let db = Db::new(SMALL).await?;
    seed_live_workload(&db.pool, POOL).await?;
    // The schema asks for this proof before capacity may be released.
    sqlx::query(
        "UPDATE workload_placements SET local_absence_proven_at=4,delayed_starts_excluded_at=4 WHERE id=?",
    )
    .bind(live_placement(POOL))
    .execute(&db.pool)
    .await?;
    sqlx::query(
        "UPDATE capacity_allocations SET state='released',released_at=4 WHERE placement_id=?",
    )
    .bind(live_placement(POOL))
    .execute(&db.pool)
    .await?;
    let schema: String =
        sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE name='workload_placements'")
            .fetch_one(&db.pool)
            .await?;
    let Some((states, _)) = schema
        .split_once("CHECK (state IN (")
        .and_then(|(_, rest)| rest.split_once(')'))
    else {
        bail!("no list of placement states in {schema}");
    };
    let states: Vec<&str> = states
        .split(',')
        .map(|state| state.trim().trim_matches('\''))
        .collect();
    let finished = ["stopped", "cleaned", "failed"];
    assert!(finished.iter().all(|state| states.contains(state)));
    for state in states {
        sqlx::query("UPDATE workload_placements SET state=? WHERE id=?")
            .bind(state)
            .bind(live_placement(POOL))
            .execute(&db.pool)
            .await?;
        // What a delete request asks first; a pool it may delete is marked
        // `deleting`, which the next state's answer does not depend on.
        assert_eq!(
            mark_pool_deleting(&db.pool, POOL).await? == PoolDeletion::StillRunning,
            !finished.contains(&state),
            "a released placement in state {state}"
        );
    }
    db.close().await
}

/// A start that was retried on another machine (0041): its intent names the
/// placement it retries, so that placement can only go after the intent. Here
/// each retry is a batch or more away from the placement it retries.
#[tokio::test]
async fn a_pool_whose_starts_were_retried_is_deleted() -> Result<()> {
    let db = Db::new(LONG).await?;
    let other = pool_rows(&db.pool, OTHER).await?;
    for (retry, retried) in [(1_400, 1), (2, 1_300), (751, 750)] {
        sqlx::query(
            "UPDATE workload_intents SET start_attempt=2,retry_of_placement_id=? WHERE id=?",
        )
        .bind(format!("{POOL}-placement-{retried}"))
        .bind(format!("{POOL}-op-{retry}"))
        .execute(&db.pool)
        .await?;
    }
    let deleted = delete_pool(&db.pool, POOL).await;
    assert!(
        matches!(deleted, Ok(true)),
        "a pool with retried starts could not be deleted: {deleted:?}"
    );
    db.assert_only_the_pool_is_gone(&other).await?;
    db.close().await
}
