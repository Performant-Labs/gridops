//! The database speed check (#197 section 7): [`check`] runs some work and
//! fails when any statement on the pool takes over 100 ms (the #179
//! slow-statement log, `db.rs`) or any write transaction holds the write lock
//! over [`WRITE_LOCK_LIMIT`]. Wave 1's rollup, backfill and host rollup
//! contract tests run their passes under it.
//!
//! How it sees the database, test builds only (`test-support`):
//! - `connect_database_path` instruments every connection it opens
//!   ([`instrument`]): SQLite's progress handler, update hook, commit hook and
//!   rollback hook, which run on the connection's own worker thread;
//! - a write transaction is timed from its first row change (update hook) to
//!   its commit or rollback;
//! - while a check is running on its database, a worker thread routes its
//!   `tracing` events to this module's dispatcher (set as that thread's
//!   default from a hook), which reads sqlx's statement log: a statement is
//!   timed from its first progress callback or row change to its log line,
//!   and
//!   sqlx's slow-statement warning names it. Other threads, and the process's
//!   global subscriber, are left alone;
//! - [`check`] ends once every statement it saw start has written its log
//!   line (sqlx writes it when the statement's cursor is dropped, which can be
//!   after the caller has its row), and fails if one has not within 10 s.
//!
//! What is timed is the work, not the machine (#247). Wall-clock time counts
//! the time a loaded machine keeps the work's threads off the CPU, or its
//! disk keeps a write waiting, as if the work had spent it: under load the
//! same synthetic week failed with "held the write lock 71 ms" and passed on
//! a rerun. So:
//! - a statement is timed by the CPU time the connection's worker thread and
//!   the thread that called [`check`] used while it ran (Linux's
//!   `/proc/<thread>/schedstat`), plus the worker's blocked time when it read
//!   from the disk (`/proc/thread-self/io`: a cold scan's reads are its own),
//!   up to [`PAGE_READ`] a page:
//!   what the statement did, whatever the machine was doing;
//! - a write transaction is timed by wall-clock time less the time those two
//!   threads spent runnable and waiting for a CPU (`run_delay`, the second
//!   field of `schedstat`) and less the time the worker spent blocked in the
//!   kernel inside statements that return no rows, but for what they read from
//!   the disk (a write's disk I/O is stretched by a busy disk; a scan's reads
//!   from a cold database still count, up to [`PAGE_READ`] a page), and never
//!   less than the CPU time the two used.
//!
//! So a full scan counts in full in both (it holds the lock as long on a busy
//! machine as on an idle one), and a transaction still counts the caller's
//! work between statements, a lock held while the caller sleeps or waits on
//! anything but a CPU, and a worker blocked inside a statement that returns
//! rows (it may be waiting for the caller to take them), except the one the
//! transaction commits in: its rows are not known until its log line, after
//! the commit, so it is taken as one that returns none (an autocommit
//! `INSERT … RETURNING` whose rows the caller takes slowly has that wait
//! taken off; an autocommit write's disk stall is why). Where the kernel has
//! no `schedstat` (macOS), both are wall-clock time, as before. [`work_time`]
//! times any work the transaction's way.
//!
//! A slower machine takes longer for the same work, though (#487: 52 to 68 ms
//! on some CI machines for what takes 20 ms on others). So before a write
//! transaction over [`WRITE_LOCK_LIMIT`] fails a check, the check times a
//! fixed piece of the same kind of work there and then ([`reference_work`])
//! and stretches the limit by how much longer than [`REFERENCE_WORK`] that
//! took, to [`MAX_STRETCH`] times at the most. The reference work has nothing
//! of the product's in it, so work that grows is not excused by it.
//!
//! Limits, by design: a write transaction is timed from its first row
//! change, so a `BEGIN IMMEDIATE` held before any write, or a write to a
//! `WITHOUT ROWID` table (no update hook), is not timed; a statement that
//! has run fewer than [`PROGRESS_OPS`] instructions and changed no row is
//! timed by the worker's CPU since the previous statement's log line, so a
//! statement that is slow only because it waited (for the lock, a CPU or
//! the disk) is not seen as slow (its writer's transaction is). A check sees
//! a worker's statements only once one of its hooks has run on that worker
//! during the check: a read that changes no row and runs under
//! [`PROGRESS_OPS`] instructions as the first statement on a connection in
//! a check (`SELECT COUNT(*)` alone, one `OP_Count` that can walk a whole
//! table) logs to that thread's own default and is not seen. Two threads waiting
//! for a CPU at once both have their waits taken off, which the CPU-time
//! floor bounds. Only the worker's and the calling thread's waits are taken
//! off: a check whose work runs its statements from other threads (a
//! multi-thread runtime moving the task) keeps those threads' waits.
//! Inside a statement the disk can't be told from anything else that blocks.
//! So one that sleeps passes if it reads little: its CPU time and
//! [`PAGE_READ`] for each page it read are all that counts, against
//! [`SLOW_STATEMENT_LIMIT`] for any statement, and against [`WRITE_LOCK_LIMIT`]
//! for one that returns no rows. So does a scan of few pages on a disk slower
//! than [`PAGE_READ`]. The kernel could tell (its per-thread block I/O delay),
//! but counts it only when the administrator has switched that on, which no CI
//! machine has.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt::{self, Debug},
    future::Future,
    io::Write as _,
    path::{Path, PathBuf},
    str::FromStr as _,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use tracing::{
    Dispatch, Event, Metadata,
    dispatcher::DefaultGuard,
    field::{Field, Visit},
    span,
    subscriber::Interest,
};

/// The longest a write transaction may hold the write lock.
pub const WRITE_LOCK_LIMIT: Duration = Duration::from_millis(50);

/// What [`reference_work`] takes on a machine of ordinary speed, on which a
/// write transaction has exactly [`WRITE_LOCK_LIMIT`].
const REFERENCE_WORK: Duration = Duration::from_millis(18);

/// How many rows [`reference_work`] inserts.
const REFERENCE_ROWS: i64 = 1_000;

/// How many patterns [`reference_work`] compiles.
const REFERENCE_PATTERNS: usize = 200;

/// The most a slow machine stretches [`WRITE_LOCK_LIMIT`].
const MAX_STRETCH: u32 = 2;

/// The most a statement is charged for reading one page of 4 KiB from the disk:
/// about ten times what an ordinary SSD takes. A spinning disk can take longer;
/// a scan there counts for less than it took, but still for this much a page.
const PAGE_READ: Duration = Duration::from_millis(1);

/// The longest a statement may take: `db.rs`'s slow-statement threshold,
/// after which sqlx logs the warning this module reads.
pub const SLOW_STATEMENT_LIMIT: Duration = Duration::from_millis(100);

/// How many SQLite VM instructions between progress callbacks.
pub const PROGRESS_OPS: i32 = 1_000;

/// The longest [`check`] waits after the work for the log lines of the
/// statements it saw start.
#[cfg(not(test))]
const LOG_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const LOG_WAIT: Duration = Duration::from_secs(1);

const SLOW_TARGET: &str = "sqlx::query";

#[derive(Default)]
struct Observations {
    armed: usize,
    found: Vec<Found>,
}

/// Something a check saw that breaks a limit.
#[derive(Clone, Debug)]
struct Found {
    text: String,
    /// For a write transaction: how long it held the write lock.
    held: Option<Duration>,
}

/// One database file's instrumentation.
#[derive(Default)]
struct DatabaseState {
    observations: Mutex<Observations>,
    /// The `schedstat` file of each thread running a check on this database.
    drivers: Mutex<Vec<PathBuf>>,
    /// The `schedstat` file of each connection's worker thread, for
    /// [`work_time`].
    workers: Mutex<Vec<PathBuf>>,
    /// Statements marked by [`statement_started`] whose log line has not
    /// come yet.
    in_flight: AtomicUsize,
    /// Every statement [`statement_started`] marked.
    #[cfg(test)]
    marked: AtomicUsize,
}

impl DatabaseState {
    fn drivers(&self) -> Vec<PathBuf> {
        self.drivers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn workers(&self) -> Vec<PathBuf> {
        self.workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn armed(&self) -> bool {
        self.lock().armed > 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Observations> {
        self.observations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, text: String) {
        self.record_found(Found { text, held: None });
    }

    fn record_found(&self, found: Found) {
        let mut observations = self.lock();
        if observations.armed > 0 {
            observations.found.push(found);
        }
    }
}

fn databases() -> &'static Mutex<HashMap<PathBuf, Arc<DatabaseState>>> {
    static DATABASES: OnceLock<Mutex<HashMap<PathBuf, Arc<DatabaseState>>>> = OnceLock::new();
    DATABASES.get_or_init(Mutex::default)
}

fn database(path: &Path) -> Option<Arc<DatabaseState>> {
    databases()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        .cloned()
}

thread_local! {
    /// The database this worker thread serves, and this module's dispatcher
    /// guard while a check is running on it.
    static WORKER: RefCell<Option<(Arc<DatabaseState>, Option<DefaultGuard>)>> =
        const { RefCell::new(None) };
    /// The statement this worker thread is running, from its first progress
    /// callback while a check is armed until its log line.
    static STATEMENT: RefCell<Option<Mark>> = const { RefCell::new(None) };
    /// This worker thread's times at its last statement log line, or when a
    /// check began routing its events here.
    static LAST_LOG: Cell<Option<ThreadTimes>> = const { Cell::new(None) };
    /// The time this worker thread has spent blocked in the kernel inside
    /// statements that returned no rows, ended ones only.
    static WRITES_BLOCKED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Called from every hook, on the connection's worker thread: remembers
/// which database the thread serves, and routes its events to this module
/// while (and only while) a check is running on it.
fn on_worker(state: &Arc<DatabaseState>) {
    let armed = state.armed();
    WORKER.with(|worker| {
        let mut worker = worker.borrow_mut();
        let entry = worker.get_or_insert_with(|| {
            if let Some(path) = this_thread_schedstat() {
                state
                    .workers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(path);
            }
            (Arc::clone(state), None)
        });
        match (armed, entry.1.is_some()) {
            (true, false) => {
                // A statement marked before this check began is not its.
                statement_ended(state);
                LAST_LOG.set(thread_times(Path::new(THIS_THREAD)));
                entry.1 = Some(tracing::dispatcher::set_default(dispatch()));
            }
            (false, true) => {
                statement_ended(state);
                entry.1 = None;
            }
            _ => {}
        }
    });
}

fn worker_database() -> Option<Arc<DatabaseState>> {
    WORKER.with(|worker| worker.borrow().as_ref().map(|(state, _)| Arc::clone(state)))
}

/// How long a thread has run, and how long it has waited, runnable, for a
/// CPU: the first two fields of Linux's `/proc/<thread>/schedstat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ThreadTimes {
    cpu: Duration,
    waited: Duration,
}

/// The calling thread's `schedstat` file.
const THIS_THREAD: &str = "/proc/thread-self/schedstat";

/// The times in `schedstat`, or `None` where there is no such file.
fn thread_times(schedstat: &Path) -> Option<ThreadTimes> {
    parse_schedstat(&std::fs::read_to_string(schedstat).ok()?)
}

fn parse_schedstat(text: &str) -> Option<ThreadTimes> {
    let mut fields = text.split_ascii_whitespace();
    let cpu = fields.next()?.parse().ok()?;
    let waited = fields.next()?.parse().ok()?;
    Some(ThreadTimes {
        cpu: Duration::from_nanos(cpu),
        waited: Duration::from_nanos(waited),
    })
}

/// The `schedstat` file of the calling thread under its own id, so another
/// thread can read it.
fn this_thread_schedstat() -> Option<PathBuf> {
    let task = std::fs::read_link("/proc/thread-self").ok()?;
    Some(Path::new("/proc").join(task).join("schedstat"))
}

/// A moment, and the times of the threads some work runs on, from which
/// [`Mark::busy`] times the work.
struct Mark {
    at: Instant,
    threads: Vec<(PathBuf, ThreadTimes)>,
    /// On a worker thread: its blocked time in writes so far
    /// ([`writes_blocked`]).
    writes_blocked: Duration,
    /// On a worker thread: the bytes it had read from storage.
    disk_reads: Option<u64>,
}

impl Mark {
    /// Now, for the threads whose `schedstat` files are `threads`.
    fn of(threads: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            at: Instant::now(),
            threads: threads
                .into_iter()
                .filter_map(|path| thread_times(&path).map(|times| (path, times)))
                .collect(),
            writes_blocked: Duration::ZERO,
            disk_reads: None,
        }
    }

    /// Now, on a worker thread of `state`'s database: the worker (first) and
    /// the threads running checks on it. Read it on the same worker.
    fn on_worker(state: &DatabaseState) -> Self {
        let mut mark = Self::of(std::iter::once(PathBuf::from(THIS_THREAD)).chain(state.drivers()));
        mark.writes_blocked = writes_blocked();
        mark.disk_reads = disk_reads();
        mark
    }

    /// On the marked worker thread: the bytes it has read from storage
    /// since the mark.
    fn read_from_disk(&self) -> Option<u64> {
        Some(disk_reads()?.saturating_sub(self.disk_reads?))
    }

    /// The times of the marked threads now, then and now, with `joined` the
    /// threads that started since the mark (all of whose times are since).
    fn times(&self, joined: &[PathBuf]) -> Vec<(ThreadTimes, ThreadTimes)> {
        let marked = self
            .threads
            .iter()
            .filter_map(|(path, then)| thread_times(path).map(|now| (*then, now)));
        let joined = joined
            .iter()
            .filter(|path| self.threads.iter().all(|(marked, _)| marked != *path))
            .filter_map(|path| thread_times(path).map(|now| (ThreadTimes::default(), now)));
        marked.chain(joined).collect()
    }

    /// On the marked worker thread: how long it has spent blocked in the
    /// kernel since the mark, out of `elapsed`.
    fn worker_blocked(&self, elapsed: Duration) -> Duration {
        match self.threads.first() {
            Some((path, then)) if path == Path::new(THIS_THREAD) => {
                thread_times(path).map_or(Duration::ZERO, |now| blocked(elapsed, *then, now))
            }
            _ => Duration::ZERO,
        }
    }

    /// On the marked worker thread: how long the work took since the mark,
    /// `elapsed` by the clock, less what [`busy`] takes off and the time the
    /// worker was blocked in writes in between.
    fn busy_on_worker(&self, elapsed: Duration) -> Duration {
        let writes = writes_blocked().saturating_sub(self.writes_blocked);
        busy(elapsed.saturating_sub(writes), self.times(&[]).into_iter())
    }

    /// On the marked worker thread: what `elapsed` since the mark was made of,
    /// for a message: the time alone does not say why a write that takes 7 ms
    /// took 90 on a loaded CI machine (#487). The two threads are given apart, as
    /// one may work while the other waits for it: the worker is also "blocked or
    /// idle" while the caller computes.
    fn parts_on_worker(&self, elapsed: Duration) -> String {
        let writes = writes_blocked().saturating_sub(self.writes_blocked);
        let threads = self
            .times(&[])
            .iter()
            .zip(["the worker", "the caller"])
            .map(|((then, now), thread)| {
                format!(
                    "{thread} {} ms on a CPU, {} ms waiting for one, {} ms blocked or idle; ",
                    now.cpu.saturating_sub(then.cpu).as_millis(),
                    now.waited.saturating_sub(then.waited).as_millis(),
                    blocked(elapsed, *then, *now).as_millis(),
                )
            })
            .collect::<Vec<_>>()
            .concat();
        let read = self.read_from_disk().map_or_else(
            || "unknown".to_owned(),
            |bytes| format!("{} KiB", bytes / 1024),
        );
        format!(
            "{} ms by the clock: {threads}taken off for waits of the worker inside statements: {} ms; read from the disk: {read}",
            elapsed.as_millis(),
            writes.as_millis(),
        )
    }
}

/// The time a thread spent neither running nor waiting for a CPU, out of
/// `elapsed`, between its times `then` and `now`.
fn blocked(elapsed: Duration, then: ThreadTimes, now: ThreadTimes) -> Duration {
    elapsed
        .saturating_sub(now.cpu.saturating_sub(then.cpu))
        .saturating_sub(now.waited.saturating_sub(then.waited))
}

/// `elapsed` less the waits for a CPU in each thread's `(then, now)` times,
/// and never less than the CPU time the threads used (up to `elapsed`).
///
/// Two threads can wait at once (the worker preempted just after it woke
/// the caller), and then both waits are taken off; the floor keeps the
/// work's own CPU time in full whatever the waits add up to.
fn busy(elapsed: Duration, times: impl Iterator<Item = (ThreadTimes, ThreadTimes)>) -> Duration {
    let (waits, worked) = times.fold(
        (Duration::ZERO, Duration::ZERO),
        |(waits, worked), (then, now)| {
            (
                waits.saturating_add(now.waited.saturating_sub(then.waited)),
                worked.saturating_add(now.cpu.saturating_sub(then.cpu)),
            )
        },
    );
    elapsed.saturating_sub(waits).max(worked.min(elapsed))
}

/// The work of a statement nothing marked, `elapsed` by sqlx's clock: the
/// worker's CPU time since its previous log line (`last_log`), up to
/// `elapsed`. Nothing marks a statement that changes no row and runs under
/// [`PROGRESS_OPS`] instructions, but one instruction can walk a whole table
/// (`SELECT COUNT(*)` is a single `OP_Count`), so its CPU still counts; a
/// statement that only waited (for the lock, a CPU or the disk) used none.
/// The worker's CPU between log lines also holds its unlogged `BEGIN` and
/// `COMMIT`, which only ever adds. Without `schedstat`, the clock.
fn unmarked_work(
    elapsed: Duration,
    last_log: Option<ThreadTimes>,
    now: Option<ThreadTimes>,
) -> Duration {
    match (last_log, now) {
        (Some(last_log), Some(now)) => now.cpu.saturating_sub(last_log.cpu).min(elapsed),
        _ => elapsed,
    }
}

/// How much of a statement's `blocked` time (the worker neither running nor
/// waiting for a CPU) is the machine's: for a statement that returned no rows,
/// all but what its own reads from the disk account for ([`reading`]), since the
/// rest is the disk busy with others' work; none otherwise. A statement that
/// returns rows may be waiting for the caller to take them.
fn excused(blocked: Duration, rows_returned: Option<u64>, read_from_disk: Option<u64>) -> Duration {
    match (rows_returned, read_from_disk) {
        (Some(0), Some(bytes)) => blocked.saturating_sub(reading(blocked, bytes)),
        _ => Duration::ZERO,
    }
}

/// How much of `blocked` a statement spent reading its `bytes` from the disk:
/// up to [`PAGE_READ`] for each page. A scan of a cold database is its own work
/// and counts in full, as no SSD is that slow; but a statement that reads three
/// pages and is blocked for 69 ms waited for the disk, not for its reads (#487).
fn reading(blocked: Duration, bytes: u64) -> Duration {
    let pages = u32::try_from(bytes.div_ceil(4_096)).unwrap_or(u32::MAX);
    PAGE_READ.saturating_mul(pages).min(blocked)
}

/// The bytes the calling thread has read from storage (`read_bytes` in
/// Linux's `/proc/thread-self/io`), or `None` where there is no such file.
fn disk_reads() -> Option<u64> {
    std::fs::read_to_string("/proc/thread-self/io")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("read_bytes:"))?
        .trim()
        .parse()
        .ok()
}

/// A marked statement's work, `elapsed` by sqlx's clock, from the CPU time
/// its threads used (`cpu`) and the time its worker was `blocked` in the
/// kernel: the CPU, and the blocked time its own reads from the disk account
/// for ([`reading`]; a scan on a cold database waits for its own pages), up to
/// `elapsed`.
fn statement_work(
    elapsed: Duration,
    cpu: Duration,
    blocked: Duration,
    read_from_disk: Option<u64>,
) -> Duration {
    let reads = read_from_disk.map_or(Duration::ZERO, |bytes| reading(blocked, bytes));
    cpu.saturating_add(reads).min(elapsed)
}

/// The CPU time the threads used between each `(then, now)` of their
/// times, up to `elapsed`.
fn worked(elapsed: Duration, times: impl Iterator<Item = (ThreadTimes, ThreadTimes)>) -> Duration {
    times
        .map(|(then, now)| now.cpu.saturating_sub(then.cpu))
        .fold(Duration::ZERO, Duration::saturating_add)
        .min(elapsed)
}

/// This worker thread's blocked time that is the machine's ([`excused`]),
/// the statement it is running included as one that returns no rows: its
/// rows are not known before its log line, and an autocommit write commits
/// inside it. So the commit of an autocommit `INSERT … RETURNING` whose rows
/// the caller takes slowly has that wait taken off (the module's Limits).
fn writes_blocked() -> Duration {
    let running = STATEMENT.with_borrow(|statement| {
        statement.as_ref().map_or(Duration::ZERO, |mark| {
            excused(
                mark.worker_blocked(mark.at.elapsed()),
                Some(0),
                mark.read_from_disk(),
            )
        })
    });
    WRITES_BLOCKED.get().saturating_add(running)
}

/// From the progress handler and the update hook: marks the start of the
/// worker's statement, if it is not marked yet.
fn statement_started(state: &DatabaseState) {
    if state.armed() && STATEMENT.with_borrow(Option::is_none) {
        let mark = Mark::on_worker(state);
        state.in_flight.fetch_add(1, Ordering::SeqCst);
        #[cfg(test)]
        state.marked.fetch_add(1, Ordering::SeqCst);
        STATEMENT.set(Some(mark));
    }
}

/// The statement marked on this worker has ended (or is no longer the
/// check's).
fn statement_ended(state: &DatabaseState) -> Option<Mark> {
    let mark = STATEMENT.take();
    if mark.is_some() {
        // A check that gave up waiting has already set the count to zero.
        let _ = state
            .in_flight
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                count.checked_sub(1)
            });
    }
    mark
}

/// Runs `work` and returns how long it took by the rule of [`check`]'s
/// timers: wall-clock time less the time the calling thread and the worker
/// threads of `db`'s connections waited for a CPU, and never less than their
/// CPU time. For a time budget that must not depend on how busy the machine
/// is (the synthetic week's 20 s). On a pool not opened by
/// `connect_database_path` in a test build, only the calling thread's
/// waits are taken off.
pub async fn work_time<T>(db: &SqlitePool, work: impl Future<Output = T>) -> (T, Duration) {
    let state = database(db.connect_options().get_filename());
    let workers = || {
        state
            .as_ref()
            .map_or_else(Vec::new, |state| state.workers())
    };
    let mark = Mark::of(this_thread_schedstat().into_iter().chain(workers()));
    let value = work.await;
    let took = busy(mark.at.elapsed(), mark.times(&workers()).into_iter());
    (value, took)
}

/// The per-connection write-transaction timer.
struct WriteTimer {
    state: Arc<DatabaseState>,
    first_write: Mutex<Option<Mark>>,
}

impl WriteTimer {
    fn first_write(&self) -> std::sync::MutexGuard<'_, Option<Mark>> {
        self.first_write
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn wrote(&self) {
        on_worker(&self.state);
        // A write statement starts at its first row change at the latest,
        // however few instructions it runs.
        statement_started(&self.state);
        self.first_write()
            .get_or_insert_with(|| Mark::on_worker(&self.state));
    }

    fn ended(&self, outcome: &str) {
        on_worker(&self.state);
        if let Some(started) = self.first_write().take() {
            let elapsed = started.at.elapsed();
            let held = started.busy_on_worker(elapsed);
            if held > WRITE_LOCK_LIMIT {
                self.state.record_found(Found {
                    text: format!(
                        "a write transaction held the write lock {} ms, less waits for the machine (over {} ms), before its {outcome} ({})",
                        held.as_millis(),
                        WRITE_LOCK_LIMIT.as_millis(),
                        started.parts_on_worker(elapsed)
                    ),
                    held: Some(held),
                });
            }
        }
    }
}

/// How long a fixed piece of work takes here and now, made of what a long
/// write transaction does: one transaction of [`REFERENCE_ROWS`] small
/// inserts, each its own statement, on a database in memory, timed as
/// [`work_time`] does, and [`REFERENCE_PATTERNS`] patterns compiled on
/// threads of their own, by the clock. The threads are there because the
/// timers can't take off what threads the work starts wait for a CPU, so a
/// busy machine stretches a transaction that waits for them. The middle of
/// three, so that one stall does not make the machine look slow.
async fn reference_work() -> anyhow::Result<Duration> {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")?;
    let path = options.get_filename().to_path_buf();
    let pool = instrument(SqlitePoolOptions::new().max_connections(1), &path)
        .connect_with(options)
        .await?;
    let times = time_reference_work(&pool).await;
    pool.close().await;
    databases()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&path);
    let mut times = times?;
    times.sort_unstable();
    Ok(times[1])
}

async fn time_reference_work(pool: &SqlitePool) -> anyhow::Result<[Duration; 3]> {
    sqlx::query("CREATE TABLE reference_work (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, at INTEGER NOT NULL)")
        .execute(pool)
        .await?;
    // The first row makes the worker thread known, so its waits for a CPU
    // are taken off, and compiles the statement.
    insert_reference_rows(pool, -1, 1).await?;
    let mut times = [Duration::ZERO; 3];
    for (round, time) in (0_i64..).zip(&mut times) {
        let (done, took) =
            work_time(pool, insert_reference_rows(pool, round, REFERENCE_ROWS)).await;
        done?;
        *time = took.saturating_add(time_reference_threads());
    }
    Ok(times)
}

/// How long [`REFERENCE_PATTERNS`] patterns take to compile on up to eight
/// threads, by the clock.
fn time_reference_threads() -> Duration {
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(8);
    let started = Instant::now();
    std::thread::scope(|scope| {
        for thread in 0..threads {
            scope.spawn(move || {
                for index in (thread..REFERENCE_PATTERNS).step_by(threads) {
                    let pattern = format!("^reference-{index}-(alpha|beta|gamma)[0-9]+$");
                    let _ = std::hint::black_box(
                        regex::RegexBuilder::new(&pattern)
                            .case_insensitive(true)
                            .build(),
                    );
                }
            });
        }
    });
    started.elapsed()
}

async fn insert_reference_rows(pool: &SqlitePool, round: i64, rows: i64) -> anyhow::Result<()> {
    let mut transaction = pool.begin().await?;
    for row in 0..rows {
        sqlx::query("INSERT INTO reference_work (name,at) VALUES (?,?)")
            .bind(format!("reference-{round}-{row}"))
            .bind(row)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// `limit` for a machine that takes `reference` for [`reference_work`]:
/// longer in proportion on a slower one, up to [`MAX_STRETCH`] times, and
/// never shorter.
fn stretched(limit: Duration, reference: Duration) -> Duration {
    limit
        .mul_f64(reference.as_secs_f64() / REFERENCE_WORK.as_secs_f64())
        .clamp(limit, limit * MAX_STRETCH)
}

/// `limit`, a time budget for work timed by [`work_time`], on this machine as
/// it is now: stretched as [`WRITE_LOCK_LIMIT`] is when it is slow.
///
/// # Errors
/// The reference work could not be run.
pub async fn on_this_machine(limit: Duration) -> anyhow::Result<Duration> {
    Ok(stretched(limit, reference_work().await?))
}

/// `found` without the write transactions that were within the limit for
/// this machine's speed. The machine is only timed when that can matter.
async fn less_the_machines_speed(mut found: Vec<Found>) -> Vec<Found> {
    let could_pass = |found: &Found| {
        found
            .held
            .is_some_and(|held| held <= WRITE_LOCK_LIMIT * MAX_STRETCH)
    };
    if !found.iter().any(could_pass) {
        return found;
    }
    let reference = match reference_work().await {
        Ok(reference) => reference,
        Err(error) => {
            // The limit stays as it is.
            let _ = writeln!(
                std::io::stderr(),
                "speed_check: no reference time: {error:#}"
            );
            return found;
        }
    };
    let limit = stretched(WRITE_LOCK_LIMIT, reference);
    let speed = format!(
        "this machine's limit is {} ms: the reference work took {:.1} ms here, {} ms on an ordinary one",
        limit.as_millis(),
        reference.as_secs_f64() * 1_000.0,
        REFERENCE_WORK.as_millis()
    );
    found.retain_mut(|found| match found.held {
        Some(held) if held <= limit => {
            // Past libtest's capture, as in [`confirmed`].
            let _ = writeln!(
                std::io::stderr(),
                "speed_check: allowed: {}; {speed}",
                found.text
            );
            false
        }
        Some(_) => {
            found.text = format!("{}; {speed}", found.text);
            true
        }
        None => true,
    });
    found
}

/// Instruments every connection of a pool on the database file `path` (the
/// pool's `get_filename()`). `connect_database_path` calls it in test
/// builds.
pub(crate) fn instrument(options: SqlitePoolOptions, path: &Path) -> SqlitePoolOptions {
    let state = Arc::clone(
        databases()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(path.to_path_buf())
            .or_default(),
    );
    options.after_connect(move |conn, _metadata| {
        let state = Arc::clone(&state);
        Box::pin(async move {
            let timer = Arc::new(WriteTimer {
                state: Arc::clone(&state),
                first_write: Mutex::new(None),
            });
            let mut handle = conn.lock_handle().await?;
            handle.set_progress_handler(PROGRESS_OPS, move || {
                on_worker(&state);
                statement_started(&state);
                true
            });
            let wrote = Arc::clone(&timer);
            handle.set_update_hook(move |_| wrote.wrote());
            let committed = Arc::clone(&timer);
            handle.set_commit_hook(move || {
                committed.ended("commit");
                true
            });
            handle.set_rollback_hook(move || timer.ended("rollback"));
            Ok(())
        })
    })
}

/// Runs `work` and fails when, on `db`'s database, any statement took over
/// [`SLOW_STATEMENT_LIMIT`] or any write transaction held the write lock
/// over [`WRITE_LOCK_LIMIT`] (stretched on a slow machine) while it ran, both
/// timed as the module says.
/// The work's own error, if any, is returned as it is.
///
/// # Errors
/// The work failed; a slow statement or a long write transaction was seen;
/// or `db` was not opened by `connect_database_path` in a test build.
pub async fn check<T>(
    db: &SqlitePool,
    work: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let path = db.connect_options().get_filename().to_path_buf();
    let state = database(&path).ok_or_else(|| {
        anyhow::anyhow!(
            "speed_check: {} was not opened by connect_database_path with test-support, so it is not instrumented",
            path.display()
        )
    })?;
    {
        let mut observations = state.lock();
        if observations.armed == 0 {
            observations.found.clear();
        }
        observations.armed += 1;
    }
    let driver = this_thread_schedstat();
    if let Some(driver) = &driver {
        state
            .drivers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(driver.clone());
    }
    let outcome = work.await;
    // The last statement's log line can come after the caller has its row,
    // later still when the worker is kept off the CPU.
    let waiting = Instant::now();
    let timed_out = loop {
        if state.in_flight.load(Ordering::SeqCst) == 0 {
            break false;
        }
        if waiting.elapsed() >= LOG_WAIT {
            break true;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    };
    if timed_out {
        // Far over the statement limit, or the check is not seeing the
        // statement log at all: either way not a pass. Only a wait that ran
        // out says so: a statement that starts after the count was seen at
        // zero (another task, another check) is not this check's.
        state.record(format!(
            "{} statement(s) had no log line {} s after the work ended",
            state.in_flight.load(Ordering::SeqCst),
            LOG_WAIT.as_secs()
        ));
    }
    if let Some(driver) = &driver {
        let mut drivers = state.drivers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = drivers.iter().position(|path| path == driver) {
            drivers.swap_remove(index);
        }
    }
    let found = {
        let mut observations = state.lock();
        observations.armed = observations.armed.saturating_sub(1);
        if observations.armed == 0 {
            if timed_out {
                // The last check out clears what never logged, so the next
                // check does not wait for it again; one still running on
                // this database keeps its own count.
                state.in_flight.store(0, Ordering::SeqCst);
            }
            std::mem::take(&mut observations.found)
        } else {
            observations.found.clone()
        }
    };
    let value = outcome?;
    let found = less_the_machines_speed(found).await;
    if found.is_empty() {
        Ok(value)
    } else {
        let found = found.into_iter().map(|found| found.text).collect();
        Err(SpeedCheckFailed { path, found }.into())
    }
}

/// [`check`]'s failure when the work itself succeeded but was too slow: a
/// slow statement or a long write transaction. [`confirmed`] tells it from
/// the work's own errors by this type.
#[derive(Debug)]
pub struct SpeedCheckFailed {
    path: PathBuf,
    found: Vec<String>,
}

impl fmt::Display for SpeedCheckFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "speed_check failed on {}:\n- {}",
            self.path.display(),
            self.found.join("\n- ")
        )
    }
}

impl std::error::Error for SpeedCheckFailed {}

/// How many times [`confirmed`] runs an attempt that only failed the speed
/// check.
pub const CONFIRM_ATTEMPTS: usize = 3;

/// Runs `attempt` (a fresh run of a test's timed work, each from its own
/// setup) until it passes, and fails only when the speed check fails on
/// every one of [`CONFIRM_ATTEMPTS`] attempts. Any other error is returned at
/// once, unretried. A pass after attempts that were too slow writes them to
/// the process's stderr, past libtest's capture.
///
/// The timers take off what they can see of a busy machine (a wait for a
/// CPU, a write's disk stall), but not all of it: memory reclaim or a stall
/// of the whole host on a loaded CI runner still once stretched a 50 ms
/// limit's transaction to 761 ms, and a rerun passed. Such a stall does not
/// repeat three times in a row; work that is really too slow is too slow on
/// every attempt, so the check still fails it.
///
/// # Errors
/// The attempt's own error, or the speed check's failures on every attempt.
pub async fn confirmed<T, F, Fut>(mut attempt: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    let mut failures = Vec::new();
    for _ in 0..CONFIRM_ATTEMPTS {
        match attempt().await {
            Ok(value) => {
                if !failures.is_empty() {
                    // Straight to the stderr handle, which libtest does not
                    // capture (it captures `eprintln!`), so a pass that
                    // needed another attempt still shows in a CI log.
                    let _ = writeln!(
                        std::io::stderr(),
                        "speed_check: passed after {} attempt(s) that were too slow:\n{}",
                        failures.len(),
                        failures.join("\n")
                    );
                }
                return Ok(value);
            }
            Err(error) if error.chain().any(|cause| cause.is::<SpeedCheckFailed>()) => {
                failures.push(format!("{error:#}"));
            }
            Err(error) => return Err(error),
        }
    }
    anyhow::bail!(
        "the speed check failed on all {CONFIRM_ATTEMPTS} attempts:\n{}",
        failures.join("\n")
    )
}

/// This module's dispatcher, registered with an inert second one.
///
/// tracing-core works out whether a callsite is of interest from every
/// registered dispatcher, except while only one is registered: then it asks
/// the default of whichever thread reaches the callsite first
/// (`Rebuilder::JustOne`). sqlx's statement log is usually first reached
/// outside a check, on a worker whose default is the process's (none in a
/// test), and was then never of interest again: the check stopped seeing
/// statements (#247). With two registered, every callsite asks both, and
/// this module's says it wants the statement log.
fn dispatch() -> &'static Dispatch {
    static DISPATCH: OnceLock<(Dispatch, Dispatch)> = OnceLock::new();
    &DISPATCH
        .get_or_init(|| (Dispatch::new(Inert), Dispatch::new(SlowStatements)))
        .1
}

/// A dispatcher interested in nothing, registered only so that there are
/// two ([`dispatch`]).
struct Inert;

impl tracing::Subscriber for Inert {
    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        Interest::never()
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::OFF)
    }

    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        false
    }

    fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

    fn event(&self, _event: &Event<'_>) {}

    fn enter(&self, _span: &span::Id) {}

    fn exit(&self, _span: &span::Id) {}
}

/// Reads sqlx's statement log for the worker thread's database: every line
/// ends the statement [`statement_started`] marked, and the slow-statement
/// warning is recorded when the statement did over [`SLOW_STATEMENT_LIMIT`]
/// of CPU work. It is only ever a
/// worker thread's default while a check runs on its database, and it is
/// interested in nothing else.
struct SlowStatements;

/// sqlx's statement log, at any level, and the `enabled!` check it makes
/// before it (a hint callsite, not an event).
fn is_statement_log(metadata: &Metadata<'_>) -> bool {
    !metadata.is_span() && metadata.target() == SLOW_TARGET
}

#[derive(Default)]
struct Fields {
    message: String,
    summary: String,
    elapsed: String,
    elapsed_secs: Option<f64>,
    rows_returned: Option<u64>,
}

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "elapsed_secs" {
            self.elapsed_secs = Some(value);
        } else {
            self.record_debug(field, &value);
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "rows_returned" {
            self.rows_returned = Some(value);
        } else {
            self.record_debug(field, &value);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_debug(field, &value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let text = format!("{value:?}");
        match field.name() {
            "message" => self.message = text,
            "summary" => text.trim_matches('"').clone_into(&mut self.summary),
            "elapsed" => self.elapsed = text,
            _ => {}
        }
    }
}

impl SlowStatements {
    /// The work of the statement whose log line this is: the CPU time the
    /// worker and the threads running checks used since it was marked, up
    /// to sqlx's `elapsed`; a statement nothing marked, by
    /// [`unmarked_work`]. Where the kernel has no `schedstat`, every
    /// statement keeps sqlx's `elapsed`.
    fn took(
        started: Option<&Mark>,
        fields: &Fields,
        last_log: Option<ThreadTimes>,
        now: Option<ThreadTimes>,
    ) -> Duration {
        let Some(elapsed) = fields
            .elapsed_secs
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        else {
            return Duration::MAX;
        };
        let Some(started) = started else {
            return unmarked_work(elapsed, last_log, now);
        };
        let blocked = started.worker_blocked(started.at.elapsed());
        let read_from_disk = started.read_from_disk();
        let writes = excused(blocked, fields.rows_returned, read_from_disk);
        WRITES_BLOCKED.set(WRITES_BLOCKED.get().saturating_add(writes));
        let times = started.times(&[]);
        if times.is_empty() {
            // No `schedstat` (macOS): the clock.
            return elapsed;
        }
        statement_work(
            elapsed,
            worked(elapsed, times.into_iter()),
            blocked,
            read_from_disk,
        )
    }
}

impl tracing::Subscriber for SlowStatements {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if is_statement_log(metadata) {
            Interest::sometimes()
        } else {
            Interest::never()
        }
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::DEBUG)
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        is_statement_log(metadata)
    }

    fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        let Some(state) = worker_database() else {
            return;
        };
        let started = statement_ended(&state);
        let now = thread_times(Path::new(THIS_THREAD));
        let last_log = LAST_LOG.replace(now);
        let mut fields = Fields::default();
        event.record(&mut fields);
        let took = Self::took(started.as_ref(), &fields, last_log, now);
        if !fields.message.contains("slow statement") || took <= SLOW_STATEMENT_LIMIT {
            return;
        }
        state.record(format!(
            "slow statement ({}, {} ms of CPU, over {} ms): {}",
            fields.elapsed,
            took.as_millis(),
            SLOW_STATEMENT_LIMIT.as_millis(),
            fields.summary
        ));
    }

    fn enter(&self, _span: &span::Id) {}

    fn exit(&self, _span: &span::Id) {}
}

impl fmt::Debug for SlowStatements {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SlowStatements")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(cpu: u64, waited: u64) -> ThreadTimes {
        ThreadTimes {
            cpu: Duration::from_millis(cpu),
            waited: Duration::from_millis(waited),
        }
    }

    /// A write statement too small for a progress callback is timed too,
    /// so that a busy disk's stall inside it is the machine's.
    #[tokio::test]
    async fn a_write_statement_is_timed_however_small() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-speed-check-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let pool = crate::connect_database_path(&directory.join("db.sqlite")).await?;
        let state = database(pool.connect_options().get_filename())
            .ok_or_else(|| anyhow::anyhow!("the pool is not instrumented"))?;
        // One connection, its schema already read, so the insert below runs
        // a handful of instructions.
        let mut conn = pool.acquire().await?;
        sqlx::query("INSERT INTO settings (key,value,updated_at) VALUES ('warm','1',1)")
            .execute(&mut *conn)
            .await?;
        let before = state.marked.load(Ordering::SeqCst);
        check(&pool, async {
            sqlx::query("INSERT INTO settings (key,value,updated_at) VALUES ('small','1',1)")
                .execute(&mut *conn)
                .await?;
            Ok(())
        })
        .await?;
        assert_eq!(state.marked.load(Ordering::SeqCst) - before, 1);
        assert_eq!(state.in_flight.load(Ordering::SeqCst), 0);
        drop(conn);
        pool.close().await;
        directory_temp.close()?;
        Ok(())
    }

    /// A statement too small to be marked (no row change, under
    /// [`PROGRESS_OPS`] instructions) is timed by the worker's CPU
    /// ([`unmarked_work`]): one that is slow by the clock only because it
    /// waited (here for the write lock, as a busy CPU would make it wait too)
    /// used next to none and is not a slow statement.
    #[tokio::test]
    async fn a_statement_too_small_to_mark_is_not_slow_by_the_clock() -> anyhow::Result<()> {
        if thread_times(Path::new(THIS_THREAD)).is_none() {
            // No `schedstat` (macOS): the clock is all there is.
            return Ok(());
        }
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-speed-check-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let pool = crate::connect_database_path(&directory.join("db.sqlite")).await?;
        let mut holder = pool.acquire().await?;
        let mut waiter = pool.acquire().await?;
        // Both connections have read the schema, so the delete below runs a
        // handful of instructions and changes no row.
        for conn in [&mut holder, &mut waiter] {
            sqlx::query("SELECT COUNT(*) FROM settings")
                .fetch_one(&mut **conn)
                .await?;
        }
        // The write lock, held without a write (which is not timed).
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *holder).await?;
        let release = async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            sqlx::query("ROLLBACK").execute(&mut *holder).await
        };
        let wait = check(&pool, async {
            let started = Instant::now();
            sqlx::query("DELETE FROM settings WHERE key='absent'")
                .execute(&mut *waiter)
                .await?;
            Ok(started.elapsed())
        });
        let (released, waited) = tokio::join!(release, wait);
        released?;
        let waited = waited?;
        assert!(
            waited > SLOW_STATEMENT_LIMIT,
            "the delete waited only {waited:?} for the lock, so this proves nothing"
        );
        drop((holder, waiter));
        pool.close().await;
        directory_temp.close()?;
        Ok(())
    }

    /// #487: a slow machine gets a longer limit in proportion, a fast one
    /// the usual, and none more than twice that.
    #[test]
    fn a_limit_follows_the_machines_speed_up_to_twice() {
        let limit = Duration::from_millis(50);
        assert_eq!(stretched(limit, Duration::ZERO), limit);
        assert_eq!(stretched(limit, REFERENCE_WORK), limit);
        assert_eq!(
            stretched(limit, REFERENCE_WORK.mul_f64(1.5)),
            limit.mul_f64(1.5)
        );
        assert_eq!(stretched(limit, REFERENCE_WORK * 10), limit * 2);
    }

    /// Whatever the machine's speed: a lock held longer than the longest
    /// limit stays a failure, and so does everything that is not a lock.
    #[tokio::test]
    async fn the_machines_speed_excuses_only_a_lock_within_twice_the_limit() {
        let found = less_the_machines_speed(vec![
            Found {
                text: "just over".to_owned(),
                held: Some(WRITE_LOCK_LIMIT * MAX_STRETCH + Duration::from_millis(1)),
            },
            Found {
                text: "allowed or not by the machine's speed".to_owned(),
                held: Some(WRITE_LOCK_LIMIT + Duration::from_millis(1)),
            },
            Found {
                text: "slow statement".to_owned(),
                held: None,
            },
        ])
        .await;
        assert!(
            found
                .iter()
                .any(|found| found.text.starts_with("just over"))
        );
        assert!(found.iter().any(|found| found.text == "slow statement"));
    }

    #[test]
    fn schedstat_is_cpu_time_then_wait_time_in_nanoseconds() {
        assert_eq!(
            parse_schedstat("15000000 40000000 12\n"),
            Some(times(15, 40))
        );
        assert_eq!(parse_schedstat(""), None);
        assert_eq!(parse_schedstat("12 x 3"), None);
    }

    #[test]
    fn the_worker_and_the_callers_waits_for_a_cpu_are_taken_off() {
        // 180 ms by the clock: the worker ran 15 ms and waited 150 ms, the
        // caller waited 10 ms.
        let worker = (times(100, 1_000), times(115, 1_150));
        let caller = (times(0, 500), times(3, 510));
        assert_eq!(
            busy(Duration::from_millis(180), [worker, caller].into_iter()),
            Duration::from_millis(20)
        );
    }

    #[test]
    fn a_sleep_is_not_a_wait_for_a_cpu() {
        // The worker ran 1 ms and waited for nothing while the caller slept.
        let worker = (times(0, 0), times(1, 0));
        assert_eq!(
            busy(Duration::from_millis(150), std::iter::once(worker)),
            Duration::from_millis(150)
        );
    }

    #[test]
    fn never_less_than_the_cpu_time_the_threads_used() {
        // Waits that overlap (the caller runnable while the worker also was)
        // can add up to more than the clock: the work's own CPU time still
        // counts in full.
        let worker = (times(0, 0), times(70, 60));
        let caller = (times(0, 0), times(10, 60));
        assert_eq!(
            busy(Duration::from_millis(140), [worker, caller].into_iter()),
            Duration::from_millis(80)
        );
        // Threads that ran at once count no more than the clock.
        assert_eq!(
            busy(Duration::from_millis(50), [worker, caller].into_iter()),
            Duration::from_millis(50)
        );
    }

    #[test]
    fn blocked_is_the_time_neither_running_nor_waiting_for_a_cpu() {
        // 100 ms by the clock: 30 ms run, 30 ms waiting for a CPU.
        assert_eq!(
            blocked(Duration::from_millis(100), times(10, 20), times(40, 50)),
            Duration::from_millis(40)
        );
        assert_eq!(
            blocked(Duration::from_millis(50), times(0, 0), times(40, 30)),
            Duration::ZERO
        );
    }

    #[test]
    fn a_statement_is_the_cpu_time_its_threads_used() {
        // 300 ms by the clock on a busy CPU: the worker ran 40 ms, the caller
        // 2 ms.
        let worker = (times(100, 0), times(140, 250));
        let caller = (times(0, 0), times(2, 8));
        assert_eq!(
            worked(Duration::from_millis(300), [worker, caller].into_iter()),
            Duration::from_millis(42)
        );
        assert_eq!(
            worked(Duration::from_millis(30), [worker, caller].into_iter()),
            Duration::from_millis(30)
        );
    }

    #[test]
    fn a_statement_nothing_marked_is_the_workers_cpu_since_its_last_log_line() {
        // `SELECT COUNT(*) FROM t` is one VM instruction (`OP_Count`) that
        // walks the whole table, so nothing marks it: 150 ms of the worker's
        // CPU since the previous statement's log line is its work.
        let last = times(1_000, 400);
        let now = times(1_150, 450);
        assert_eq!(
            unmarked_work(Duration::from_millis(210), Some(last), Some(now)),
            Duration::from_millis(150)
        );
        // One that only waited (no CPU) did no work.
        assert_eq!(
            unmarked_work(Duration::from_millis(300), Some(now), Some(now)),
            Duration::ZERO
        );
        // No `schedstat`: the clock.
        assert_eq!(
            unmarked_work(Duration::from_millis(300), None, None),
            Duration::from_millis(300)
        );
    }

    #[test]
    fn a_write_that_read_from_the_disk_keeps_its_stalls() {
        let stalled = Duration::from_millis(30);
        // A write that read nothing from the disk: its stall is the disk
        // being busy with others' writes.
        assert_eq!(excused(stalled, Some(0), Some(0)), stalled);
        // A write that read pages from the disk (a scan on a cold
        // database): those reads are its own work.
        assert_eq!(excused(stalled, Some(0), Some(30 * 4_096)), Duration::ZERO);
        assert_eq!(excused(stalled, Some(0), Some(u64::MAX)), Duration::ZERO);
        // One page does not take 30 ms: the rest is the disk being busy (#487).
        assert_eq!(
            excused(stalled, Some(0), Some(4_096)),
            Duration::from_millis(29)
        );
        // Unknown reads, or a statement that returned rows: nothing excused.
        assert_eq!(excused(stalled, Some(0), None), Duration::ZERO);
        assert_eq!(excused(stalled, Some(3), Some(0)), Duration::ZERO);
    }

    /// A statement the check saw start and never saw log fails the check
    /// once the wait for its log line runs out, rather than passing quietly.
    #[tokio::test]
    async fn a_statement_that_never_logs_fails_the_check() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-speed-check-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let pool = crate::connect_database_path(&directory.join("db.sqlite")).await?;
        let state = database(pool.connect_options().get_filename())
            .ok_or_else(|| anyhow::anyhow!("the pool is not instrumented"))?;
        state.in_flight.fetch_add(1, Ordering::SeqCst);
        let outcome = check(&pool, async { Ok(()) }).await;
        let in_flight = state.in_flight.swap(0, Ordering::SeqCst);
        pool.close().await;
        directory_temp.close()?;
        let error = match outcome {
            Ok(()) => anyhow::bail!("a statement that never logged passed the check"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("no log line"), "{error}");
        assert_eq!(in_flight, 0, "the next check would wait for it again");
        Ok(())
    }

    /// A check that gives up on a statement that never logged leaves the
    /// count alone while another check on the same database still runs:
    /// that one must go on waiting for its own statements.
    #[tokio::test]
    async fn a_check_that_gives_up_leaves_a_running_checks_count_alone() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-speed-check-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let pool = crate::connect_database_path(&directory.join("db.sqlite")).await?;
        let state = database(pool.connect_options().get_filename())
            .ok_or_else(|| anyhow::anyhow!("the pool is not instrumented"))?;
        state.in_flight.fetch_add(1, Ordering::SeqCst);
        let still_running = check(&pool, async {
            tokio::time::sleep(LOG_WAIT * 2).await;
            Ok(())
        });
        let gives_up = async {
            let outcome = check(&pool, async { Ok(()) }).await;
            (outcome, state.in_flight.load(Ordering::SeqCst))
        };
        let (running, (gave_up, left)) = tokio::join!(still_running, gives_up);
        let after = state.in_flight.load(Ordering::SeqCst);
        pool.close().await;
        directory_temp.close()?;
        assert!(gave_up.is_err(), "the check that gave up passed");
        assert!(running.is_err(), "the still-running check passed");
        assert_eq!(
            left, 1,
            "the check that gave up cleared a running check's count"
        );
        assert_eq!(after, 0, "the last check out leaves the count for the next");
        Ok(())
    }

    #[test]
    fn a_statement_that_read_from_the_disk_counts_its_reads() {
        let cpu = Duration::from_millis(20);
        let blocked = Duration::from_millis(150);
        // A scan on a cold database: 20 ms of CPU and 150 ms waiting for
        // pages it read from the disk. The reads are its work.
        assert_eq!(
            statement_work(Duration::from_millis(180), cpu, blocked, Some(150 * 4_096)),
            Duration::from_millis(170)
        );
        // Blocked as long for sixteen pages: the disk was busy with others.
        assert_eq!(
            statement_work(Duration::from_millis(180), cpu, blocked, Some(65_536)),
            Duration::from_millis(36)
        );
        // Blocked without reading (a busy disk's write stall, or waiting
        // for the lock): only its CPU.
        assert_eq!(
            statement_work(Duration::from_millis(180), cpu, blocked, Some(0)),
            cpu
        );
        assert_eq!(
            statement_work(Duration::from_millis(180), cpu, blocked, None),
            cpu
        );
        // Never more than the clock.
        assert_eq!(
            statement_work(Duration::from_millis(100), cpu, blocked, Some(150 * 4_096)),
            Duration::from_millis(100)
        );
    }

    #[test]
    fn without_schedstat_the_clock_is_kept() {
        assert_eq!(
            busy(Duration::from_millis(70), std::iter::empty()),
            Duration::from_millis(70)
        );
    }

    fn too_slow() -> anyhow::Error {
        SpeedCheckFailed {
            path: PathBuf::from("db"),
            found: vec!["a write transaction held the write lock 761 ms".to_owned()],
        }
        .into()
    }

    #[tokio::test]
    async fn confirmed_reruns_an_attempt_that_was_only_too_slow() -> anyhow::Result<()> {
        let mut runs = 0;
        let value = confirmed(|| {
            runs += 1;
            let run = runs;
            async move {
                if run < CONFIRM_ATTEMPTS {
                    Err(too_slow().context("a pass"))
                } else {
                    Ok(run)
                }
            }
        })
        .await?;
        assert_eq!(value, CONFIRM_ATTEMPTS);
        Ok(())
    }

    #[tokio::test]
    async fn confirmed_fails_work_too_slow_on_every_attempt() -> anyhow::Result<()> {
        let mut runs = 0;
        let outcome: anyhow::Result<()> = confirmed(|| {
            runs += 1;
            async { Err(too_slow()) }
        })
        .await;
        let Err(error) = outcome else {
            anyhow::bail!("work too slow on every attempt passed");
        };
        let error = format!("{error:#}");
        assert_eq!(runs, CONFIRM_ATTEMPTS);
        assert!(error.contains("all 3 attempts"), "{error}");
        assert!(error.contains("761 ms"), "{error}");
        Ok(())
    }

    #[tokio::test]
    async fn confirmed_returns_the_works_own_error_at_once() -> anyhow::Result<()> {
        let mut runs = 0;
        let outcome: anyhow::Result<()> = confirmed(|| {
            runs += 1;
            async { Err(anyhow::anyhow!("the rollup lost a row")) }
        })
        .await;
        let Err(error) = outcome else {
            anyhow::bail!("the work's own error was lost");
        };
        assert_eq!(runs, 1);
        assert_eq!(format!("{error:#}"), "the rollup lost a row");
        Ok(())
    }
}
