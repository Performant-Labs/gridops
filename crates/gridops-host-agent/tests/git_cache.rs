//! The per-machine Git cache (#297), driven with real `git` the way a GitHub
//! runner drives it.
//!
//! GitHub is played by `git http-backend` behind a local TLS endpoint with
//! its own CA, which the cache is told to trust (`Config::with_upstream`).
//! It knows two repositories, `acme/widgets` and `acme/secret`, and three
//! tokens: [`ADMIN`] reads both, [`READER`] reads `acme/widgets` only (GitHub
//! answers 404 for the other), and [`REVOKED`] reads nothing (401). It
//! records every request it is sent.
//!
//! A client is configured only as a runner container is: the `-e` values the
//! cache gives a runner (`Handle::runner_args`), with the CA certificate read
//! where the runner's `--mount` takes it from, and the job's token in
//! `http.https://github.com/.extraheader`, which is where `actions/checkout`
//! puts it. Its fetch is the one `actions/checkout` runs.
//!
//! The cache runs `git` from PATH, as the Docker runtime runs `docker`. Each
//! test reruns itself with a `git` first on PATH that records its arguments
//! (one call per line, in `git-calls`; a `git fetch --stdin` with the
//! refspecs it read, #385) and then runs the real one, so a test sees every
//! git command the cache runs. The tests themselves run the real
//! `git` by its path. While a test holds pack making ([`HOLD`]), the
//! recording `git` makes every `upload-pack` and `pack-objects` the cache
//! runs wait (after recording it) until the test lets go.
//!
//! A job's `git` says it is one in its user agent ([`JOB_AGENT`]), which the
//! cache passes on with whatever of the job's it sends to GitHub; so the
//! stand-in tells the cache's own requests (a refresh's `git fetch`, a
//! warm-up) from a job's. It can hold the cache's own fetches of a commit
//! until the test releases them, then answer or cut the answer short as a
//! reset connection does ([`Treatment`]); cut short every answer to the
//! cache's own requests ([`GitHub::outage`]);
//! and serve a repository to a request with no credential, as GitHub serves
//! a public one ([`GitHub::publish`]). For #385 it can also cut short, or
//! answer with a status of the test's choosing, a job's next fetches that
//! reach it ([`GitHub::fault_jobs`]).
//!
//! For #327 it can also play a GitHub App installed on both repositories
//! ([`StandInApp`]), whose key each test generates: a token endpoint under
//! `/api` that checks the JWT it is sent against the key's public half and
//! the `contents: read` the request asks for, then mints a token that reads
//! both repositories until it expires. A test can make that endpoint fail,
//! shorten the tokens' life, and refuse the App's tokens with a status of
//! its choosing.
//!
//! For #401 it can also leave connections hanging while they are set up
//! ([`Door`]): accept one and never answer its TLS handshake, or, on Linux,
//! never complete its TCP connect. It counts the connections it is opened.
//!
//! For #406 the cache is given an amount of memory for the copy its history
//! check makes, and a directory of the test's own on a real tmpfs to put it
//! in ([`rerun_with_tmpfs`]). Where a check put its copy is read from the
//! `git index-pack` calls the cache made ([`Fixture::copies_since`]).

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write as _},
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    pin::Pin,
    process::Output,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use base64::Engine as _;
use gridops_host_agent::git_cache;
use http_body_util::{BodyExt as _, Full, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response,
    body::{Bytes, Frame, Incoming},
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    process::Command,
};
use tokio_rustls::{TlsAcceptor, rustls};

const OWNER: &str = "acme";
const WIDGETS: &str = "widgets";
const SECRET: &str = "secret";
/// Reads both repositories.
const ADMIN: &str = "ghs_0297AdminTokenReadsBothRepositories";
/// Reads `acme/widgets` only.
const READER: &str = "ghs_0297ReaderTokenReadsWidgetsOnly";
/// GitHub knows no such token.
const REVOKED: &str = "ghs_0297RevokedTokenReadsNothing";
/// A gzip header, then a block of the reserved deflate type: no gzip
/// decoder takes it.
const CORRUPT_GZIP: &[u8] = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03not a deflate stream";

/// `actions/checkout`'s refspecs for `fetch-depth: 0`: every branch and
/// every tag.
const ALL_BRANCHES: &str = "+refs/heads/*:refs/remotes/origin/*";
const ALL_TAGS: &str = "+refs/tags/*:refs/tags/*";
/// An upload-pack argument no git sends: the cache can't know what it asks.
const UNKNOWN_ARGUMENT: &str = "frobnicate-a-future-argument";
/// A commit neither a mirror nor GitHub has.
const NOWHERE: &str = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

/// Set in the rerun: the test's directory, the real `git`, and PATH without
/// the recording `git`.
const DIR_VAR: &str = "GRIDOPS_GIT_CACHE_TEST_DIR";
const GIT_VAR: &str = "GRIDOPS_GIT_CACHE_TEST_GIT";
const PATH_VAR: &str = "GRIDOPS_GIT_CACHE_TEST_PATH";
/// No step of a test may take longer than this.
const STEP: Duration = Duration::from_secs(60);
/// While this file is in the test's directory, the cache's `upload-pack`
/// and `pack-objects` wait (#315: a check that proves what a client gets
/// makes a pack).
const HOLD: &str = "hold-pack-making";
/// The git commands [`HOLD`] stops.
const PACK_MAKING: [&str; 2] = ["upload-pack", "pack-objects"];
/// How long a test waits for the cache to answer a fetch it must not hold
/// up, or for something it does in the background.
const SOON: Duration = Duration::from_secs(20);
/// A job's `git`'s user agent (`http.userAgent`). The cache passes it on with
/// whatever of the job's it sends GitHub; its own `git` sends git's own.
const JOB_AGENT: &str = "git/2.53.0 (a GridOps job)";
/// What in a user agent marks a job's request.
const JOB_MARK: &str = "GridOps job";
/// #323: the request-path refresh limit the tests set
/// (`Config::with_request_refresh_limit`).
const LIMIT: Duration = Duration::from_secs(3);
/// What a fetch answered after [`LIMIT`] may take beyond it: the job's own
/// `git`, and its fetch passed through to GitHub. Less than the limit, so a
/// request that waits the limit twice is not answered in time.
const MARGIN: Duration = Duration::from_millis(2500);
/// #323 AC3: a limit long enough that an answer "at once" and one "after the
/// limit" cannot be confused.
const LONG_LIMIT: Duration = Duration::from_secs(30);
/// #323 AC3: how soon after the refresh fails every request waiting on it
/// must be answered.
const AT_ONCE: Duration = Duration::from_secs(5);
/// #323 AC4: the warm-up interval the tests set (`Config::with_warm_interval`).
const WARM: Duration = Duration::from_millis(400);
/// #323 AC4: the window the tests set (`Config::with_warm_window`).
const WINDOW: Duration = Duration::from_secs(3);
/// Requests of the cache's own that come within this of the one before are
/// one warm-up run.
const ONE_RUN: Duration = Duration::from_millis(150);
/// The stall limit the stall test sets (`Config::with_stall_limit`): far
/// below [`SOON`], while the request-path limit stays at its 60 s default.
const STALL_LIMIT: Duration = Duration::from_secs(2);
/// #385: the waits before the cache tries a failed fetch from GitHub again,
/// short for the tests (`Config::with_retry_waits`).
const QUICK_RETRIES: [Duration; 2] = [Duration::from_millis(100), Duration::from_millis(100)];
/// #385: how many files the repository a partial clone checks out holds:
/// enough that the checkout's one fetch of their blobs, and the mirror's
/// answer to which of them it holds, are each far over a pipe's buffer.
const MANY_FILES: usize = 4000;
/// #327: the stand-in GitHub App's id, and its one installation's.
const APP_ID: &str = "3270";
const INSTALLATION_ID: &str = "32701";
/// #327: the App's settings, as `docs/fleet-agent.md` documents them.
const APP_ID_SETTING: &str = "GRIDOPS_AGENT_GIT_CACHE_APP_ID";
const APP_INSTALLATION_SETTING: &str = "GRIDOPS_AGENT_GIT_CACHE_APP_INSTALLATION_ID";
const APP_KEY_SETTING: &str = "GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE";
/// #327: how long a token the stand-in App mints lasts, as GitHub's do,
/// unless a test sets [`SHORT_TOKEN`].
const APP_TOKEN_LIFETIME: Duration = Duration::from_hours(1);
/// #327: a token's life in the renewal test: longer than any one warm-up
/// takes, short enough to run out while the test runs.
const SHORT_TOKEN: Duration = Duration::from_secs(5);

/// #401: the bound on setting up a connection that the tests set
/// (`Config::with_connect_bound`), except the one that checks the default.
/// Less than the two seconds [`GitHub::slow`] holds an answer.
const BOUND: Duration = Duration::from_millis(1500);
/// #401: how much later than it is due a new connection may come: a `git`
/// started again on a busy machine.
const SLACK: Duration = Duration::from_secs(1);
/// #401: how long the stand-in GitHub takes over a slow transfer: far longer
/// than [`BOUND`].
const SLOW_TRANSFER: Duration = Duration::from_secs(4);
/// #401: the stand-in's listen backlog, few enough to fill
/// ([`Door::shut`]), and far more than any test connects at once.
const BACKLOG: u32 = 64;

/// #406: set in the rerun: the test's directory on a memory file system.
const MEMORY_VAR: &str = "GRIDOPS_GIT_CACHE_TEST_MEMORY";
/// #406: set in CI, where a machine with no memory file system must fail
/// these tests, not skip them.
const REQUIRE_TMPFS_VAR: &str = "GRIDOPS_TEST_REQUIRE_TMPFS";
/// #406: where the tests look for a memory file system.
const TMPFS: &str = "/dev/shm";
/// #406: while this file is in the test's directory, the next `git
/// pack-objects` the cache runs is given its lines as more revisions, once
/// ([`Fixture::cut_the_next_pack`]).
const CUT: &str = "cut-next-pack";
/// #406: while this file is in the test's directory, the next `git
/// index-pack` the cache runs cannot write a file past a few hundred bytes,
/// once ([`Fixture::fail_the_next_copys_writes`]).
const UNWRITABLE: &str = "fail-next-copy";
const MIB: u64 = 1 << 20;
/// #406: an available memory no check could be short of.
const PLENTY: u64 = 64 << 30;

/// `actions/checkout`'s fetch for `fetch-depth: 0`, after `fetch`.
const FULL: [&str; 5] = [
    "--prune",
    "--no-recurse-submodules",
    "origin",
    ALL_BRANCHES,
    ALL_TAGS,
];

/// The test's directory, the real `git` and PATH without the recording one.
struct Run {
    dir: PathBuf,
    git: PathBuf,
    path: String,
}

/// In the rerun: its [`Run`]. Otherwise reruns this binary's test `test`
/// with the recording `git` first on PATH and answers `None`.
fn rerun(test: &str) -> Result<Option<Run>> {
    rerun_with(test, &[])
}

/// [`rerun`], the test's process started with `variables` as well.
fn rerun_with(test: &str, variables: &[(&str, String)]) -> Result<Option<Run>> {
    if let Some(dir) = std::env::var_os(DIR_VAR) {
        return Ok(Some(Run {
            dir: PathBuf::from(dir),
            git: PathBuf::from(std::env::var(GIT_VAR)?),
            path: std::env::var(PATH_VAR)?,
        }));
    }
    let path = std::env::var("PATH")?;
    let git = std::env::split_paths(&path)
        .map(|directory| directory.join("git"))
        .find(|candidate| candidate.is_file())
        .context("these tests need `git` on PATH")?;
    let dir_temp = tempfile::Builder::new()
        .prefix("gridops-git-cache-")
        .tempdir()?;
    let dir = dir_temp.path().to_path_buf();
    let bin = dir.join("bin");
    fs::create_dir_all(&bin)?;
    let recording = bin.join("git");
    let held = PACK_MAKING
        .iter()
        .map(|command| format!("*\" {command} \"*"))
        .collect::<Vec<_>>()
        .join("|");
    fs::write(
        &recording,
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" fetch \"*\" --stdin \"*) input=$(cat) ;; *) input= ;; esac\nprintf '%s\\n' \"$* $(printf '%s' \"$input\" | tr '\\n' ' ')\" >> '{calls}'\ncase \" $* \" in {held}) while [ -e '{hold}' ]; do sleep 0.1; done ;; esac\ncase \" $* \" in *\" pack-objects \"*) if mv '{cut}' '{cut}-used' 2>/dev/null; then cat - '{cut}-used' | '{git}' \"$@\"; exit $?; fi ;; esac\ncase \" $* \" in *\" index-pack \"*) if mv '{unwritable}' '{unwritable}-used' 2>/dev/null; then trap '' XFSZ; ulimit -f 1; fi ;; esac\ncase \" $* \" in *\" fetch \"*\" --stdin \"*) printf '%s\\n' \"$input\" | '{git}' \"$@\"; exit $? ;; esac\nexec '{git}' \"$@\"\n",
            calls = dir.join("git-calls").display(),
            hold = dir.join(HOLD).display(),
            cut = dir.join(CUT).display(),
            unwritable = dir.join(UNWRITABLE).display(),
            git = git.display()
        ),
    )?;
    fs::set_permissions(&recording, fs::Permissions::from_mode(0o755))?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(["--exact", test, "--nocapture"])
        .env("PATH", format!("{}:{path}", bin.display()))
        .env(DIR_VAR, &dir)
        .env(GIT_VAR, &git)
        .env(PATH_VAR, &path);
    // Nothing of the caller's may route or reconfigure these git calls.
    for variable in [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_PROTOCOL",
    ] {
        command.env_remove(variable);
    }
    command.envs(variables.iter().map(|(name, value)| (name, value)));
    let output = command.output()?;
    let calls = fs::read_to_string(dir.join("git-calls")).unwrap_or_default();
    ensure!(
        output.status.success(),
        "{test} failed\n--- stdout\n{}\n--- stderr\n{}\n--- the git commands the cache ran\n{calls}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(None)
}

/// #406: [`rerun`], with a directory of the test's own on a real tmpfs, removed
/// when the test ends. Where there is none the test is skipped, saying so
/// past the test harness's capture, unless [`REQUIRE_TMPFS_VAR`] is set.
fn rerun_with_tmpfs(test: &str) -> Result<Option<(Run, PathBuf)>> {
    if let Some(memory) = std::env::var_os(MEMORY_VAR) {
        return Ok(rerun(test)?.map(|run| (run, PathBuf::from(memory))));
    }
    if !on_tmpfs(Path::new(TMPFS)) {
        ensure!(
            std::env::var_os(REQUIRE_TMPFS_VAR).is_none(),
            "{REQUIRE_TMPFS_VAR} is set, and {TMPFS} is not a tmpfs: {test} cannot run"
        );
        writeln!(
            io::stderr(),
            "SKIPPED {test}: {TMPFS} is not a tmpfs on this machine, and the test needs a real memory file system"
        )?;
        return Ok(None);
    }
    let memory = tempfile::Builder::new()
        .prefix("gridops-git-cache-memory-")
        .tempdir_in(TMPFS)?;
    // Open to others, so what keeps the copy private is the cache's doing.
    fs::set_permissions(memory.path(), fs::Permissions::from_mode(0o755))?;
    let variable = (MEMORY_VAR, memory.path().to_string_lossy().into_owned());
    ensure!(
        rerun_with(test, &[variable])?.is_none(),
        "{DIR_VAR} is set without {MEMORY_VAR}"
    );
    memory.close()?;
    Ok(None)
}

/// Whether `path` is on a tmpfs, as `stat` reads it from the kernel.
fn on_tmpfs(path: &Path) -> bool {
    std::process::Command::new("stat")
        .args(["-f", "-c", "%T"])
        .arg(path)
        .output()
        .is_ok_and(|output| output.status.success() && output.stdout.trim_ascii() == b"tmpfs")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// What `actions/checkout` puts after `basic` for `token`.
fn credential(token: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"))
}

/// The real `git` in `dir`, with no user or system configuration.
fn git(run: &Run, dir: &Path) -> Command {
    let mut command = Command::new(&run.git);
    command
        .arg("-C")
        .arg(dir)
        .env("PATH", &run.path)
        .env("HOME", run.dir.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    command
}

async fn output(mut command: Command) -> Result<Output> {
    Ok(tokio::time::timeout(STEP, command.output())
        .await
        .context(format!("{command:?} took over {STEP:?}"))??)
}

/// Runs `command`, which must succeed, and answers its trimmed stdout.
async fn succeed(command: Command) -> Result<String> {
    let shown = format!("{command:?}");
    let output = output(command).await?;
    ensure!(
        output.status.success(),
        "{shown} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn run_git(run: &Run, dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = git(run, dir);
    command.args(args);
    succeed(command).await
}

/// A request GitHub was sent.
struct Seen {
    path: String,
    body: Vec<u8>,
    gzip: bool,
    /// How many objects the pack in GitHub's answer holds, when it holds
    /// one.
    objects: Option<u32>,
    /// When it came.
    at: Instant,
    /// A job's ([`JOB_AGENT`]), passed through by the cache; otherwise the
    /// cache's own.
    job: bool,
    /// GitHub cut its answer short ([`Cut`]).
    reset: bool,
    /// What followed `basic` in its `Authorization`, if anything did.
    credential: Option<String>,
}

impl Seen {
    /// An upload-pack call asking for `sha`'s objects (a gzipped body is
    /// counted, since it can't be read here).
    fn fetches(&self, sha: &str) -> bool {
        self.path.ends_with("/git-upload-pack")
            && (self.gzip
                || (!contains(&self.body, b"command=ls-refs")
                    && contains(&self.body, format!("want {sha}").as_bytes())))
    }

    /// An upload-pack call that fetches objects: any but a ref listing (a
    /// gzipped body is counted, since it can't be read here).
    fn fetch_call(&self) -> bool {
        self.path.ends_with("/git-upload-pack")
            && (self.gzip || !contains(&self.body, b"command=ls-refs"))
    }
}

/// The object count of the pack in an upload-pack answer, if it has one.
fn pack_objects(answer: &[u8]) -> Option<u32> {
    let at = answer
        .windows(8)
        .position(|window| window == b"PACK\0\0\0\x02" || window == b"PACK\0\0\0\x03")?;
    let count = answer.get(at + 8..at + 12)?;
    Some(u32::from_be_bytes(count.try_into().ok()?))
}

/// Whether an upload-pack `answer` is framed whole: every pkt-line is
/// there in full and the last is a flush (`0000`). An answer cut short is
/// not.
fn framed_whole(answer: &[u8]) -> bool {
    let mut at = 0;
    let mut last = None;
    while at < answer.len() {
        let Some(length) = answer
            .get(at..at + 4)
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| usize::from_str_radix(hex, 16).ok())
        else {
            return false;
        };
        last = Some(length);
        at += if length < 4 { 4 } else { length };
    }
    at == answer.len() && last == Some(0)
}

/// That the job got GitHub's whole answer, `through` the cache, as
/// `direct` from GitHub (#385). GitHub makes a pack afresh for each request
/// and its deltas may differ between two, so an answer with a pack is the
/// same when it has the same status, a pack of as many objects, and is
/// framed whole; any other answer is the same byte for byte.
fn same_answer(what: &str, through: &(u16, Vec<u8>), direct: &(u16, Vec<u8>)) -> Result<()> {
    let same = match pack_objects(&direct.1) {
        Some(objects) => {
            through.0 == direct.0
                && pack_objects(&through.1) == Some(objects)
                && framed_whole(&through.1)
        }
        None => through == direct,
    };
    ensure!(
        same,
        "{what}: through the cache the job got {} ({} bytes, {:?} objects, framed whole: {}); straight from GitHub {} ({} bytes, {:?} objects)",
        through.0,
        through.1.len(),
        pack_objects(&through.1),
        framed_whole(&through.1),
        direct.0,
        direct.1.len(),
        pack_objects(&direct.1)
    );
    Ok(())
}

/// The stand-in GitHub.
struct GitHub {
    projects: PathBuf,
    git: PathBuf,
    path: String,
    /// The repositories each credential reads.
    readers: HashMap<String, Vec<String>>,
    seen: Mutex<Vec<Seen>>,
    /// A commit whose fetches GitHub holds for two seconds.
    slow: Mutex<Option<String>>,
    /// The repositories (`owner/repo`) a request with no credential reads,
    /// as GitHub's public ones.
    public: Mutex<HashSet<String>>,
    /// What GitHub does with the cache's own fetches of a commit.
    stall: Mutex<Option<Stall>>,
    /// Counts the test's releases of the fetches [`Treatment`] holds.
    releases: tokio::sync::watch::Sender<u64>,
    /// While set, GitHub cuts short its answer to every request of the
    /// cache's own ([`Cut`]): an outage the jobs' requests do not see.
    outage: AtomicBool,
    /// #327: the GitHub App, when the test gave the cache one.
    app: Option<StandInApp>,
    /// #385: what GitHub does with each of a job's next fetches, in turn;
    /// once they are used up, it answers them.
    job_faults: Mutex<Vec<JobFault>>,
    /// #401: how it treats the connections it is opened.
    door: Door,
}

/// #401: the connections the stand-in GitHub is opened, and what it does with
/// them before any request.
#[derive(Default)]
struct Door {
    opened: Mutex<Vec<Connection>>,
    /// Whether each of the next connections is left hanging, in turn; once
    /// they are used up, `hang_all` decides.
    plan: Mutex<Vec<bool>>,
    /// While set, every connection past the plan is left hanging.
    hang_all: AtomicBool,
    /// While set, a connection left hanging is sent the start of the
    /// server's side of the handshake ([`HALF_HELLO`]) first.
    half_hello: AtomicBool,
    /// How many connections left hanging the other side has closed.
    given_up: AtomicUsize,
    /// While set, a new connection takes one request, then is closed, so
    /// each request needs a connection of its own.
    single_use: AtomicBool,
    /// While set, GitHub closes the connection of the next request it gets,
    /// with no answer.
    drop_next: AtomicBool,
    /// How long the answers to the cache's own fetches take to send, a few
    /// bytes at a time.
    trickle: Mutex<Option<Duration>>,
    /// While true, GitHub accepts no connection.
    shut: tokio::sync::watch::Sender<bool>,
}

/// #401: the start of a TLS 1.2 or 1.3 server's answer to a client's hello:
/// a handshake record of 122 bytes, a `ServerHello` of 118, and the first few
/// of them.
const HALF_HELLO: &[u8] = b"\x16\x03\x03\x00\x7a\x02\x00\x00\x76\x03\x03\x00\x01\x02\x03";

/// #401: a connection opened to the stand-in GitHub.
#[derive(Clone, Copy, Debug)]
struct Connection {
    at: Instant,
    /// The port it came from.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    from: u16,
    /// Accepted, and its TLS handshake never completed.
    hung: bool,
}

impl Door {
    /// Each of the next connections is left hanging or not, as `plan` says.
    fn hang(&self, plan: &[bool]) {
        *lock(&self.plan) = plan.to_vec();
    }

    /// Records a connection from `from`; whether to leave it hanging.
    fn open(&self, from: u16) -> bool {
        let hung = {
            let mut plan = lock(&self.plan);
            if plan.is_empty() {
                self.hang_all.load(Ordering::Acquire)
            } else {
                plan.remove(0)
            }
        };
        lock(&self.opened).push(Connection {
            at: Instant::now(),
            from,
            hung,
        });
        hung
    }

    fn count(&self) -> usize {
        lock(&self.opened).len()
    }

    /// The connections opened after the first `mark`.
    fn since(&self, mark: usize) -> Vec<Connection> {
        lock(&self.opened).get(mark..).unwrap_or_default().to_vec()
    }
}

/// #401: marks a stand-in answer to be sent over this long ([`Trickle`]).
#[derive(Clone, Copy)]
struct SentOver(Duration);

/// #401: a body sent a few bytes at a time, at even intervals: slow, and
/// never still for long.
struct Trickle {
    rest: Bytes,
    piece: usize,
    ticks: tokio::time::Interval,
}

impl Trickle {
    const PIECES: u32 = 40;

    fn new(body: Bytes, over: Duration) -> Self {
        Self {
            piece: body.len().div_ceil(Self::PIECES as usize).max(1),
            rest: body,
            ticks: tokio::time::interval(over / Self::PIECES),
        }
    }
}

impl hyper::body::Body for Trickle {
    type Data = Bytes;
    type Error = Reset;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Reset>>> {
        if self.rest.is_empty() {
            return Poll::Ready(None);
        }
        std::task::ready!(self.ticks.poll_tick(context));
        let piece = self.piece.min(self.rest.len());
        Poll::Ready(Some(Ok(Frame::data(self.rest.split_to(piece)))))
    }
}

/// #385: what the stand-in GitHub does with a job's fetch instead of
/// answering it.
#[derive(Clone, Copy, Debug)]
enum JobFault {
    /// Cuts its answer short ([`Cut`]), as a lossy link does.
    Cut,
    /// Answers this status, with a short text.
    Status(u16),
}

/// #327: the stand-in's GitHub App, installed on every repository it
/// serves: the public half of the App's key, what its token endpoint was
/// sent and minted, and what the test makes it do.
struct StandInApp {
    key: rsa::RsaPublicKey,
    /// How long the next token it mints lasts.
    lifetime: Mutex<Duration>,
    minted: Mutex<Vec<Minted>>,
    /// When each request to the token endpoint came, whatever its answer.
    attempts: Mutex<Vec<Instant>>,
    /// Every JWT the token endpoint was sent.
    jwts: Mutex<Vec<String>>,
    /// Why the token endpoint turned a request down, each time.
    rejected: Mutex<Vec<String>>,
    /// While set, the token endpoint answers this status and mints nothing.
    failing: Mutex<Option<u16>>,
    /// While set, a request carrying one of its tokens gets this status.
    refusing: Mutex<Option<u16>>,
    /// When a request carrying one of its tokens got `refusing`, and which.
    refused: Mutex<Vec<(Instant, u16)>>,
    /// When a request carried one of its tokens past its expiry.
    expired: Mutex<Vec<Instant>>,
}

/// A token the stand-in App minted.
struct Minted {
    token: String,
    expires: chrono::DateTime<chrono::Utc>,
}

impl StandInApp {
    fn new(key: rsa::RsaPublicKey) -> Self {
        Self {
            key,
            lifetime: Mutex::new(APP_TOKEN_LIFETIME),
            minted: Mutex::new(Vec::new()),
            attempts: Mutex::new(Vec::new()),
            jwts: Mutex::new(Vec::new()),
            rejected: Mutex::new(Vec::new()),
            failing: Mutex::new(None),
            refusing: Mutex::new(None),
            refused: Mutex::new(Vec::new()),
            expired: Mutex::new(Vec::new()),
        }
    }

    /// Checks `jwt` as GitHub checks an App's: RS256, signed with the App's
    /// key, issued by the App, current, and expiring within ten minutes.
    fn verify(&self, jwt: &str) -> Result<()> {
        use rsa::signature::Verifier as _;
        let decode = |part: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(part);
        let mut parts = jwt.split('.');
        let (Some(header), Some(claims), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            anyhow::bail!("it is not three dot-separated parts");
        };
        let decoded: serde_json::Value = serde_json::from_slice(&decode(header)?)?;
        ensure!(decoded["alg"] == "RS256", "its alg is {}", decoded["alg"]);
        let signature = rsa::pkcs1v15::Signature::try_from(decode(signature)?.as_slice())?;
        rsa::pkcs1v15::VerifyingKey::<sha2::Sha256>::new(self.key.clone())
            .verify(format!("{header}.{claims}").as_bytes(), &signature)
            .context("it is not signed with the App's key")?;
        let claims: serde_json::Value = serde_json::from_slice(&decode(claims)?)?;
        let issuer = match &claims["iss"] {
            serde_json::Value::String(issuer) => issuer.clone(),
            serde_json::Value::Number(issuer) => issuer.to_string(),
            other => anyhow::bail!("its iss is {other}"),
        };
        ensure!(
            issuer == APP_ID,
            "its iss is {issuer}, not the App's id {APP_ID}"
        );
        let now = chrono::Utc::now().timestamp();
        let issued = claims["iat"].as_i64().context("it has no iat")?;
        let expires = claims["exp"].as_i64().context("it has no exp")?;
        ensure!(
            issued <= now + 5,
            "it was issued {}s from now",
            issued - now
        );
        ensure!(
            expires > now && expires <= now + 10 * 60,
            "it expires {}s from now, not within GitHub's ten minutes",
            expires - now
        );
        Ok(())
    }
}

/// What the stand-in GitHub does with one of the cache's own fetches of the
/// commit a [`Stall`] names; a job's are always answered.
#[derive(Clone, Copy, Debug)]
enum Treatment {
    /// Holds it until the test's next [`GitHub::release`], then answers it.
    Hold,
    /// Holds it until the test's next [`GitHub::release`], then cuts its
    /// answer short ([`Cut`]): the refresh fails as on a reset connection.
    HoldThenReset,
    /// #385: cuts its answer short at once.
    Reset,
    /// #385: answers it at once.
    Answer,
}

/// The cache's own fetches of `sha`, treated by `plan` in turn; once it is
/// used up its last applies to every later one.
struct Stall {
    sha: String,
    plan: Vec<Treatment>,
    /// How many have come.
    taken: usize,
}

/// The stand-in cut the connection in the middle of its answer.
#[derive(Debug)]
struct Reset;

impl std::fmt::Display for Reset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the stand-in GitHub cut the connection")
    }
}

impl std::error::Error for Reset {}

/// A stand-in answer's body: GitHub's, or [`Cut`].
type Body = UnsyncBoxBody<Bytes, Reset>;

/// The body of an answer cut short, as a reset connection cuts it: a first
/// chunk, then, once that is sent, the end of the connection. Not an answer
/// that never starts: curl sends a request again, once, when a connection it
/// reused closes before the answer starts.
struct Cut {
    /// Sent the first chunk; the connection ends once this sleep is over.
    after: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl hyper::body::Body for Cut {
    type Data = Bytes;
    type Error = Reset;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Reset>>> {
        match self.after.as_mut() {
            None => {
                self.after = Some(Box::pin(tokio::time::sleep(Duration::from_millis(200))));
                Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"0008NAK\n")))))
            }
            Some(after) => after.as_mut().poll(context).map(|()| Some(Err(Reset))),
        }
    }
}

/// A `200` upload-pack answer [`Cut`] short.
fn cut() -> Response<Body> {
    let mut response = Response::new(Cut { after: None }.boxed_unsync());
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/x-git-upload-pack-result"),
    );
    response
}

impl GitHub {
    /// From now on, the cache's own fetches of `sha` are treated by `plan`.
    fn stall(&self, sha: &str, plan: &[Treatment]) {
        *lock(&self.stall) = Some(Stall {
            sha: sha.to_owned(),
            plan: plan.to_vec(),
            taken: 0,
        });
    }

    /// Lets go of every fetch held now; one that comes later waits for the
    /// next release.
    fn release(&self) {
        self.releases.send_modify(|releases| *releases += 1);
    }

    /// How many of the cache's own fetches of the stalled commit have come.
    fn stalled(&self) -> usize {
        lock(&self.stall).as_ref().map_or(0, |stall| stall.taken)
    }

    /// Waits, at most [`SOON`], until `count` of the cache's own fetches of
    /// the stalled commit have come; an error saying `what` otherwise.
    async fn until_stalled(&self, count: usize, what: &str) -> Result<()> {
        let deadline = Instant::now() + SOON;
        while self.stalled() < count {
            ensure!(Instant::now() < deadline, "{what} within {SOON:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }

    /// #385: a job's next fetches that reach GitHub get `faults`, in turn.
    fn fault_jobs(&self, faults: &[JobFault]) {
        *lock(&self.job_faults) = faults.to_vec();
    }

    /// #385: how many of a job's upload-pack calls that fetch objects
    /// GitHub got.
    fn job_fetch_calls(&self) -> usize {
        lock(&self.seen)
            .iter()
            .filter(|seen| seen.job && seen.fetch_call())
            .count()
    }

    /// `acme/<repo>` reads with no credential from now on.
    fn publish(&self, repo: &str) {
        lock(&self.public).insert(format!("{OWNER}/{repo}"));
    }

    /// Starts or ends an outage of the cache's own requests.
    fn outage(&self, on: bool) {
        self.outage.store(on, Ordering::Release);
    }

    /// When each request of the cache's own for `acme/widgets` came after
    /// GitHub's `mark`th request, and whether its answer was cut short.
    fn cache_requests(&self, mark: usize) -> Vec<(Instant, bool)> {
        let prefix = format!("/{OWNER}/{WIDGETS}");
        lock(&self.seen)
            .get(mark..)
            .unwrap_or_default()
            .iter()
            .filter(|seen| !seen.job && seen.path.starts_with(&prefix))
            .map(|seen| (seen.at, seen.reset))
            .collect()
    }

    /// How many of a job's requests ending in `suffix` GitHub got.
    fn job_requests(&self, suffix: &str) -> usize {
        lock(&self.seen)
            .iter()
            .filter(|seen| seen.job && seen.path.ends_with(suffix))
            .count()
    }

    /// The treatment of the cache's own request, which `fetches` tells
    /// whether it fetches a commit, when it fetches the stalled one.
    fn treatment(&self, fetches: impl Fn(&str) -> bool) -> Option<Treatment> {
        let mut stall = lock(&self.stall);
        let stall = stall.as_mut().filter(|stall| fetches(&stall.sha))?;
        let treatment = stall
            .plan
            .get(stall.taken)
            .or_else(|| stall.plan.last())
            .copied();
        stall.taken += 1;
        treatment
    }

    /// Holds a request until the test's next release.
    async fn held(&self) {
        let mut releases = self.releases.subscribe();
        let at = *releases.borrow_and_update();
        let _ = releases.wait_for(|releases| *releases > at).await;
    }

    fn mark_reset(&self, index: usize) {
        if let Some(seen) = lock(&self.seen).get_mut(index) {
            seen.reset = true;
        }
    }

    /// How many upload-pack calls asked for `sha`'s objects.
    fn fetches(&self, sha: &str) -> usize {
        lock(&self.seen)
            .iter()
            .filter(|seen| seen.fetches(sha))
            .count()
    }

    /// How many upload-pack calls that fetch objects GitHub got.
    fn fetch_calls(&self) -> usize {
        lock(&self.seen)
            .iter()
            .filter(|seen| seen.fetch_call())
            .count()
    }

    /// #327: the stand-in's App; an error when the test gave it none.
    fn app(&self) -> Result<&StandInApp> {
        self.app.as_ref().context("the stand-in GitHub has no App")
    }

    /// #327: the expiry of the App's token whose header value is `basic`
    /// and `credential`, when it is one the App minted.
    fn app_token(&self, credential: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        let app = self.app.as_ref()?;
        lock(&app.minted)
            .iter()
            .find(|minted| self::credential(&minted.token) == credential)
            .map(|minted| minted.expires)
    }

    /// #327: how many tokens the App minted.
    fn mints(&self) -> usize {
        self.app.as_ref().map_or(0, |app| lock(&app.minted).len())
    }

    /// #327: what `credential` is, for a message, never the credential.
    fn describe(&self, credential: Option<&str>) -> &'static str {
        match credential {
            None => "no credential",
            Some(credential) if self.app_token(credential).is_some() => "the App's token",
            Some(credential) if self.readers.contains_key(credential) => "a job's token",
            Some(_) => "a credential the stand-in does not know",
        }
    }

    /// #327: each request of the cache's own for `acme/<repo>` after
    /// GitHub's `mark`th request: when it came and its credential.
    fn own_requests(&self, repo: &str, mark: usize) -> Vec<(Instant, Option<String>)> {
        let prefix = format!("/{OWNER}/{repo}");
        lock(&self.seen)
            .get(mark..)
            .unwrap_or_default()
            .iter()
            .filter(|seen| !seen.job && seen.path.starts_with(&prefix))
            .map(|seen| (seen.at, seen.credential.clone()))
            .collect()
    }

    /// #327: the warm-up runs ([`runs`]) the App's token was refused with
    /// `status` in, from the App's `mark`th refusal on.
    fn refused_runs(&self, status: u16, mark: usize) -> Vec<Instant> {
        let Some(app) = &self.app else {
            return Vec::new();
        };
        let refused: Vec<Instant> = lock(&app.refused)
            .get(mark..)
            .unwrap_or_default()
            .iter()
            .filter(|(_, refused)| *refused == status)
            .map(|(at, _)| *at)
            .collect();
        runs(&refused)
    }

    /// #327: what the App's token endpoint was asked and did, for a
    /// message when a warm-up with its token did not happen.
    fn app_report(&self) -> String {
        self.app.as_ref().map_or_else(
            || "the stand-in GitHub has no App".to_owned(),
            |app| {
                let mut reasons: Vec<String> = Vec::new();
                for reason in lock(&app.rejected).iter() {
                    if !reasons.contains(reason) {
                        reasons.push(reason.clone());
                    }
                }
                format!(
                    "the stand-in App's token endpoint was asked {} time(s) and minted {} token(s); it turned requests down because: {reasons:?}",
                    lock(&app.attempts).len(),
                    lock(&app.minted).len(),
                )
            },
        )
    }

    /// #327: the App's token endpoint's answer to `parts` and `body`:
    /// `POST /api/app/installations/<installation>/access_tokens` with a
    /// User-Agent (GitHub's API requires one), the App's current JWT and a
    /// body asking for `contents: read`, and no more, mints a token for the
    /// lifetime the test set; anything else is turned down, and why is kept.
    fn mint(
        &self,
        parts: &hyper::http::request::Parts,
        body: &[u8],
    ) -> Result<Response<Full<Bytes>>> {
        let Some(app) = &self.app else {
            return text(404, "Not Found");
        };
        lock(&app.attempts).push(Instant::now());
        let reject = |status: u16, why: String| {
            lock(&app.rejected).push(why);
            text(status, "The stand-in GitHub App turned the request down.")
        };
        let expected = format!("/api/app/installations/{INSTALLATION_ID}/access_tokens");
        if parts.method != hyper::Method::POST || parts.uri.path() != expected {
            return reject(
                404,
                format!("{} {}, not POST {expected}", parts.method, parts.uri.path()),
            );
        }
        if let Some(status) = *lock(&app.failing) {
            return text(
                status,
                "The stand-in GitHub App's token endpoint is failing.",
            );
        }
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        if header("user-agent").is_none_or(str::is_empty) {
            return reject(403, "no User-Agent, which GitHub's API requires".to_owned());
        }
        let Some(jwt) = header("authorization")
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, jwt)| jwt.trim().to_owned())
        else {
            return reject(401, "no Bearer JWT".to_owned());
        };
        lock(&app.jwts).push(jwt.clone());
        if let Err(why) = app.verify(&jwt) {
            return reject(401, format!("the JWT: {why:#}"));
        }
        let asked: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        if asked.get("permissions") != Some(&serde_json::json!({ "contents": "read" })) {
            return reject(
                422,
                format!("the body {asked} does not ask for contents: read alone"),
            );
        }
        let token = format!("ghs_0327AppToken{}", uuid::Uuid::new_v4().simple());
        let lifetime = chrono::TimeDelta::from_std(*lock(&app.lifetime))?;
        let expires = chrono::SubsecRound::trunc_subsecs(chrono::Utc::now() + lifetime, 0);
        lock(&app.minted).push(Minted {
            token: token.clone(),
            expires,
        });
        let answer = serde_json::json!({
            "token": token,
            "expires_at": expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "permissions": { "contents": "read" },
            "repository_selection": "all",
        });
        Ok(Response::builder()
            .status(201)
            .header("content-type", "application/json; charset=utf-8")
            .body(Full::from(answer.to_string()))?)
    }

    /// GitHub's answer to `request`; `None` to cut it short ([`Cut`]).
    async fn answer(&self, request: Request<Incoming>) -> Result<Option<Response<Full<Bytes>>>> {
        let (parts, body) = request.into_parts();
        let body = body.collect().await?.to_bytes();
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let path = parts.uri.path().to_owned();
        if path.starts_with("/api/") {
            return self.mint(&parts, &body).map(Some);
        }
        let gzip = header("content-encoding").is_some_and(|encoding| encoding.contains("gzip"));
        let job = header("user-agent").is_some_and(|agent| agent.contains(JOB_MARK));
        let outage = !job && self.outage.load(Ordering::Acquire);
        let credential = header("authorization").and_then(|value| {
            value
                .split_once(' ')
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
                .map(|(_, credential)| credential.trim().to_owned())
        });
        let seen = |reset| Seen {
            path: path.clone(),
            body: body.to_vec(),
            gzip,
            objects: None,
            at: Instant::now(),
            job,
            reset,
            credential: credential.clone(),
        };
        let wanted = |sha: &str| seen(false).fetches(sha);
        let slow = lock(&self.slow).clone().filter(|sha| wanted(sha));
        let index = {
            let mut recorded = lock(&self.seen);
            recorded.push(seen(outage));
            recorded.len() - 1
        };
        if outage {
            return Ok(None);
        }

        // `/<owner>/<repo>[.git]/<service>`, as GitHub takes both forms.
        let mut segments = path.trim_start_matches('/').splitn(3, '/');
        let (Some(owner), Some(repo), Some(service)) =
            (segments.next(), segments.next(), segments.next())
        else {
            return text(404, "Not Found").map(Some);
        };
        let repo = repo.trim_end_matches(".git");
        let name = format!("{owner}/{repo}");
        let public = lock(&self.public).contains(&name);
        let app_token = credential
            .as_deref()
            .and_then(|credential| self.app_token(credential));
        if let (Some(app), Some(expires)) = (&self.app, app_token) {
            // The App is installed on every repository the stand-in serves.
            if chrono::Utc::now() >= expires {
                lock(&app.expired).push(Instant::now());
                return unauthorized().map(Some);
            }
            let refusing = *lock(&app.refusing);
            if let Some(status) = refusing {
                lock(&app.refused).push((Instant::now(), status));
                if status == 401 {
                    return unauthorized().map(Some);
                }
                return text(status, "The stand-in GitHub refuses the App's token.").map(Some);
            }
        } else {
            match credential
                .as_ref()
                .map(|credential| self.readers.get(credential))
            {
                None if public => {}
                None | Some(None) => return unauthorized().map(Some),
                Some(Some(repositories)) if !public && !repositories.contains(&name) => {
                    return text(404, "Repository not found.").map(Some);
                }
                Some(Some(_)) => {}
            }
        }
        if slow.is_some() {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if job && seen(false).fetch_call() {
            let fault = {
                let mut faults = lock(&self.job_faults);
                (!faults.is_empty()).then(|| faults.remove(0))
            };
            match fault {
                Some(JobFault::Cut) => {
                    self.mark_reset(index);
                    return Ok(None);
                }
                Some(JobFault::Status(status)) => {
                    return Ok(Some(Response::builder().status(status).body(
                        Full::from(format!("The stand-in GitHub answers {status}.")),
                    )?));
                }
                None => {}
            }
        }
        let treatment = if job { None } else { self.treatment(wanted) };
        match treatment {
            Some(Treatment::Hold) => self.held().await,
            Some(Treatment::HoldThenReset) => {
                self.held().await;
                self.mark_reset(index);
                return Ok(None);
            }
            Some(Treatment::Reset) => {
                self.mark_reset(index);
                return Ok(None);
            }
            Some(Treatment::Answer) | None => {}
        }

        let mut command = Command::new(&self.git);
        command
            .arg("http-backend")
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", &self.projects)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_PROJECT_ROOT", &self.projects)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("PATH_INFO", format!("/{owner}/{repo}.git/{service}"))
            .env("REQUEST_METHOD", parts.method.as_str())
            .env("QUERY_STRING", parts.uri.query().unwrap_or_default())
            .env("REMOTE_ADDR", "127.0.0.1")
            .env("CONTENT_LENGTH", body.len().to_string())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        if let Some(kind) = header("content-type") {
            command.env("CONTENT_TYPE", kind);
        }
        if let Some(protocol) = header("git-protocol") {
            command.env("GIT_PROTOCOL", protocol);
        }
        if gzip {
            command.env("HTTP_CONTENT_ENCODING", "gzip");
        }
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        let input = body.clone();
        let feeding = tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
        });
        let output = child.wait_with_output().await?;
        let _ = feeding.await;

        // A CGI answer: headers, a blank line, the body.
        let stdout = output.stdout;
        let (end, gap) = stdout
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|at| (at, 4))
            .or_else(|| {
                stdout
                    .windows(2)
                    .position(|window| window == b"\n\n")
                    .map(|at| (at, 2))
            })
            .context(format!(
                "http-backend gave no headers: {}",
                String::from_utf8_lossy(&output.stderr)
            ))?;
        let mut status = 200;
        let mut response = Response::builder();
        for line in String::from_utf8_lossy(&stdout[..end]).lines() {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("status") {
                status = value
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .parse()?;
            } else {
                response = response.header(name.trim(), value.trim());
            }
        }
        let answer = stdout[end + gap..].to_vec();
        if let Some(seen) = lock(&self.seen).get_mut(index) {
            seen.objects = pack_objects(&answer);
        }
        let mut response = response.status(status).body(Full::from(answer))?;
        if let Some(over) = *lock(&self.door.trickle)
            && !job
            && seen(false).fetch_call()
        {
            response.extensions_mut().insert(SentOver(over));
        }
        Ok(Some(response))
    }
}

fn text(status: u16, body: &'static str) -> Result<Response<Full<Bytes>>> {
    Ok(Response::builder().status(status).body(Full::from(body))?)
}

/// GitHub's answer to a credential it does not take, or to none.
fn unauthorized() -> Result<Response<Full<Bytes>>> {
    Ok(Response::builder()
        .status(401)
        .header("www-authenticate", "Basic realm=\"GitHub\"")
        .body(Full::from("Unauthorized"))?)
}

/// #327: an RSA key, 2048 bits and PKCS #1 PEM, as GitHub gives an App's. The
/// same for every test of the program: making one takes a test build a while.
fn app_key() -> Result<(rsa::RsaPrivateKey, String)> {
    use rsa::pkcs1::EncodeRsaPrivateKey as _;
    static KEY: Mutex<Option<(rsa::RsaPrivateKey, String)>> = Mutex::new(None);
    let mut made = KEY.lock().unwrap_or_else(PoisonError::into_inner);
    if made.is_none() {
        let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?;
        let pem = key.to_pkcs1_pem(rsa::pkcs1::LineEnding::LF)?.to_string();
        *made = Some((key, pem));
    }
    made.clone().context("the key was just made")
}

/// A TLS acceptor for `127.0.0.1`, and the PEM of the CA that signed it.
fn tls() -> Result<(TlsAcceptor, String)> {
    let ca_key = rcgen::KeyPair::generate()?;
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
        rcgen::KeyUsagePurpose::DigitalSignature,
    ];
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "stand-in GitHub CA");
    let ca = rcgen::CertifiedIssuer::self_signed(ca_params, ca_key)?;
    let leaf_key = rcgen::KeyPair::generate()?;
    let mut leaf_params =
        rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])?;
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = leaf_params.signed_by(&leaf_key, &ca)?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![leaf.der().clone()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
    )?;
    Ok((TlsAcceptor::from(Arc::new(config)), ca.pem()))
}

/// Serves `github` over TLS on a free local port; answers its base URL.
fn serve(github: Arc<GitHub>, acceptor: TlsAcceptor) -> Result<String> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.bind("127.0.0.1:0".parse()?)?;
    let listener = socket.listen(BACKLOG)?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let mut shut = github.door.shut.subscribe();
        loop {
            if shut.wait_for(|shut| !*shut).await.is_err() {
                return;
            }
            let accepted = tokio::select! {
                biased;
                _ = shut.changed() => continue,
                accepted = listener.accept() => accepted,
            };
            let Ok((mut stream, from)) = accepted else {
                return;
            };
            let acceptor = acceptor.clone();
            let github = Arc::clone(&github);
            let hung = github.door.open(from.port());
            let keep_alive = !github.door.single_use.load(Ordering::Acquire);
            tokio::spawn(async move {
                if hung {
                    if github.door.half_hello.load(Ordering::Acquire) {
                        // Once the client has sent its hello, as a server does.
                        let mut hello = [0; 4096];
                        let _ = stream.read(&mut hello).await;
                        let _ = stream.write_all(HALF_HELLO).await;
                    }
                    // Takes what it is sent and answers no more, until the
                    // other side gives up.
                    let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
                    github.door.given_up.fetch_add(1, Ordering::AcqRel);
                    return;
                }
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(move |request| {
                    let github = Arc::clone(&github);
                    async move {
                        let answer = github.answer(request).await;
                        if github.door.drop_next.swap(false, Ordering::AcqRel) {
                            return Err(Reset);
                        }
                        Ok(match answer {
                            Ok(Some(response)) => {
                                let over = response.extensions().get::<SentOver>().copied();
                                let (parts, body) = response.into_parts();
                                let body = match over {
                                    Some(SentOver(over)) => {
                                        let whole = body
                                            .collect()
                                            .await
                                            .map_err(|never| match never {})?
                                            .to_bytes();
                                        Trickle::new(whole, over).boxed_unsync()
                                    }
                                    None => body.map_err(|never| match never {}).boxed_unsync(),
                                };
                                Response::from_parts(parts, body)
                            }
                            Ok(None) => cut(),
                            Err(error) => Response::builder()
                                .status(500)
                                .body(
                                    Full::from(format!("{error:#}"))
                                        .map_err(|never| match never {})
                                        .boxed_unsync(),
                                )
                                .unwrap_or_default(),
                        })
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .keep_alive(keep_alive)
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(format!("https://{address}"))
}

/// The environment a runner container gets from `args`, with a mounted
/// file's container path replaced by the host path it is mounted from.
fn runner_environment(args: &[String]) -> Result<Vec<(String, String)>> {
    let mut variables = Vec::new();
    let mut mounts = HashMap::new();
    for pair in args.windows(2) {
        match pair[0].as_str() {
            "-e" => {
                if let Some((name, value)) = pair[1].split_once('=') {
                    variables.push((name.to_owned(), value.to_owned()));
                }
            }
            "--mount" => {
                let fields: HashMap<&str, &str> = pair[1]
                    .split(',')
                    .filter_map(|field| field.split_once('='))
                    .collect();
                if let (Some(source), Some(target)) = (fields.get("source"), fields.get("target")) {
                    mounts.insert((*target).to_owned(), (*source).to_owned());
                }
            }
            _ => {}
        }
    }
    ensure!(
        !variables.is_empty(),
        "the cache gives a runner no environment: {args:?}"
    );
    Ok(variables
        .into_iter()
        .map(|(name, value)| {
            let value = mounts.get(&value).cloned().unwrap_or(value);
            (name, value)
        })
        .collect())
}

/// An upstream repository: the bare one GitHub serves and a clone to commit in.
struct Repository {
    bare: PathBuf,
    work: PathBuf,
}

async fn repository(run: &Run, projects: &Path, name: &str) -> Result<Repository> {
    let bare = projects.join(OWNER).join(format!("{name}.git"));
    let work = run.dir.join("work").join(name);
    fs::create_dir_all(&bare)?;
    fs::create_dir_all(&work)?;
    run_git(run, &bare, &["init", "-q", "--bare", "-b", "main"]).await?;
    // As GitHub, which serves any commit of the repository by its id, and
    // takes a partial clone's filter (#385).
    run_git(
        run,
        &bare,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    )
    .await?;
    run_git(run, &bare, &["config", "uploadpack.allowFilter", "true"]).await?;
    run_git(run, &work, &["init", "-q", "-b", "main"]).await?;
    Ok(Repository { bare, work })
}

/// Commits `content` as `notes.txt` (beside a file every commit keeps) and
/// pushes it to GitHub; answers the commit.
async fn commit(run: &Run, repository: &Repository, content: &str) -> Result<String> {
    fs::write(
        repository.work.join("README.md"),
        "A repository the Git cache test serves.\n",
    )?;
    fs::write(repository.work.join("notes.txt"), format!("{content}\n"))?;
    run_git(run, &repository.work, &["add", "-A"]).await?;
    run_git(run, &repository.work, &["commit", "-q", "-m", content]).await?;
    let bare = repository.bare.to_string_lossy().into_owned();
    run_git(
        run,
        &repository.work,
        &["push", "-q", &bare, "HEAD:refs/heads/main"],
    )
    .await?;
    run_git(run, &repository.work, &["rev-parse", "HEAD"]).await
}

/// Captures every log line of the process, at every level.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    /// Captures every log line of this test's process from now on.
    fn start() -> Result<Self> {
        let captured = Self::default();
        let writer = captured.clone();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .try_init()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(captured)
    }

    fn lines(&self) -> String {
        String::from_utf8_lossy(&lock(&self.0)).into_owned()
    }

    /// The first warning, within [`SOON`], for which `matches` holds; an
    /// error naming `what` when none comes.
    async fn warning(&self, what: &str, matches: impl Fn(&str) -> bool) -> Result<String> {
        let deadline = Instant::now() + SOON;
        loop {
            let lines = self.lines();
            if let Some(line) = lines
                .lines()
                .find(|line| line.contains(" WARN ") && matches(line))
            {
                return Ok(line.to_owned());
            }
            ensure!(
                Instant::now() < deadline,
                "the cache logged no warning {what} within {SOON:?}; its log:\n{lines}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Captured {
    /// The lines logged at info or warning level for which `matches` holds.
    fn logged(&self, matches: impl Fn(&str) -> bool) -> Vec<String> {
        self.lines()
            .lines()
            .filter(|line| (line.contains(" INFO ") || line.contains(" WARN ")) && matches(line))
            .map(str::to_owned)
            .collect()
    }
}

impl io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Fixture {
    run: Run,
    github: Arc<GitHub>,
    widgets: Repository,
    /// `acme/widgets`' commits, oldest first.
    commits: Vec<String>,
    /// `acme/secret`'s one commit.
    secret: String,
    /// `acme/secret`, for a test that pushes to it (#327).
    secret_repository: Repository,
    root: PathBuf,
    cache: git_cache::Handle,
    environment: Vec<(String, String)>,
    /// The stand-in GitHub's base URL, for a request that skips the cache.
    upstream: String,
    /// #327: the folder holding the App's key file, outside the cache root,
    /// when the cache has the App.
    app_dir: Option<PathBuf>,
    /// #327: the App's key, PEM, when the cache has the App.
    app_key: Option<String>,
}

async fn fixture(run: Run) -> Result<Fixture> {
    fixture_with(run, |config| config).await
}

/// [`fixture`], its cache configured by `configure` as well.
async fn fixture_with(
    run: Run,
    configure: impl FnOnce(git_cache::Config) -> git_cache::Config,
) -> Result<Fixture> {
    build(run, false, configure).await
}

/// #327: [`fixture_with`], the cache given the stand-in's GitHub App as
/// the agent gives it one: its settings read by `git_cache::app_settings`,
/// the key a file of its own (0600, in a 0700 folder outside the state
/// directory), and the App's API at the stand-in's `/api`.
async fn app_fixture(
    run: Run,
    configure: impl FnOnce(git_cache::Config) -> git_cache::Config,
) -> Result<Fixture> {
    build(run, true, configure).await
}

/// The fixture, with the App when `with_app`.
async fn build(
    run: Run,
    with_app: bool,
    configure: impl FnOnce(git_cache::Config) -> git_cache::Config,
) -> Result<Fixture> {
    fs::create_dir_all(run.dir.join("home"))?;
    let projects = run.dir.join("github");
    let widgets = repository(&run, &projects, WIDGETS).await?;
    let commits = vec![
        commit(&run, &widgets, "zero").await?,
        commit(&run, &widgets, "one").await?,
    ];
    let secret_repository = repository(&run, &projects, SECRET).await?;
    let secret = commit(&run, &secret_repository, "classified").await?;

    let both = vec![format!("{OWNER}/{WIDGETS}"), format!("{OWNER}/{SECRET}")];
    let key = if with_app { Some(app_key()?) } else { None };
    let github = Arc::new(GitHub {
        projects,
        git: run.git.clone(),
        path: run.path.clone(),
        readers: HashMap::from([
            (credential(ADMIN), both),
            (credential(READER), vec![format!("{OWNER}/{WIDGETS}")]),
        ]),
        seen: Mutex::new(Vec::new()),
        slow: Mutex::new(None),
        public: Mutex::new(HashSet::new()),
        stall: Mutex::new(None),
        releases: tokio::sync::watch::Sender::new(0),
        outage: AtomicBool::new(false),
        app: key
            .as_ref()
            .map(|(key, _)| StandInApp::new(key.to_public_key())),
        job_faults: Mutex::new(Vec::new()),
        door: Door::default(),
    });
    let (acceptor, github_ca) = tls()?;
    let base = serve(Arc::clone(&github), acceptor)?;
    let github_ca_file = run.dir.join("github-ca.pem");
    fs::write(&github_ca_file, github_ca)?;

    // As systemd's StateDirectory: 0700, the agent user's.
    let state = run.dir.join("state");
    fs::create_dir(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    let root = state.join("git-cache");
    let mut config = git_cache::Config::new(root.clone(), "127.0.0.1:0".parse()?)
        .with_upstream(&base, Some(github_ca_file));
    let mut app_dir = None;
    if let Some((_, pem)) = &key {
        let dir = run.dir.join("app");
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let file = dir.join("key.pem");
        fs::write(&file, pem)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        let app = git_cache::app_settings(
            Some(APP_ID),
            Some(INSTALLATION_ID),
            Some(file.to_str().context("the key file's path is not UTF-8")?),
        )
        .context("the cache took no App from settings naming a readable RSA key")?;
        config = config.with_app(app).with_app_api(format!("{base}/api"));
        app_dir = Some(dir);
    }
    let cache = git_cache::start(configure(config)).await?;
    let environment = runner_environment(&cache.runner_args())?;
    Ok(Fixture {
        run,
        github,
        widgets,
        commits,
        secret,
        secret_repository,
        root,
        cache,
        environment,
        upstream: base,
        app_dir,
        app_key: key.map(|(_, pem)| pem),
    })
}

impl Fixture {
    /// A job's empty checkout of `OWNER/repo`, as `actions/checkout` sets it
    /// up: its remote (no `.git`) and the job's token as an extra header.
    async fn client(&self, token: &str, repo: &str) -> Result<PathBuf> {
        let dir = self
            .run
            .dir
            .join("clients")
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&dir)?;
        run_git(&self.run, &dir, &["init", "-q"]).await?;
        run_git(
            &self.run,
            &dir,
            &[
                "remote",
                "add",
                "origin",
                &format!("https://github.com/{OWNER}/{repo}"),
            ],
        )
        .await?;
        run_git(
            &self.run,
            &dir,
            &[
                "config",
                "--local",
                "http.https://github.com/.extraheader",
                &format!("AUTHORIZATION: basic {}", credential(token)),
            ],
        )
        .await?;
        run_git(
            &self.run,
            &dir,
            &["config", "--local", "http.userAgent", JOB_AGENT],
        )
        .await?;
        Ok(dir)
    }

    /// `git` in `dir` with only what a runner container gets.
    fn runner_git(&self, dir: &Path, args: &[&str]) -> Command {
        let mut command = git(&self.run, dir);
        command.envs(self.environment.iter().map(|(name, value)| (name, value)));
        command.args(args);
        command
    }

    /// `actions/checkout`'s fetch of `sha`: depth 1 unless `full`.
    async fn fetch(&self, dir: &Path, sha: &str, full: bool) -> Result<Output> {
        let refspec = format!("+{sha}:refs/remotes/origin/main");
        let mut args = vec![
            "-c",
            "protocol.version=2",
            "fetch",
            "--no-tags",
            "--prune",
            "--no-recurse-submodules",
        ];
        if !full {
            args.push("--depth=1");
        }
        args.extend(["origin", refspec.as_str()]);
        output(self.runner_git(dir, &args)).await
    }

    /// `fetch`, which must succeed.
    async fn fetched(&self, dir: &Path, sha: &str, full: bool) -> Result<()> {
        let output = self.fetch(dir, sha, full).await?;
        ensure!(
            output.status.success(),
            "the fetch of {sha} through the cache failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    /// `fetch` of `sha` at depth 1, which must succeed within `bound`;
    /// answers when it was answered.
    async fn fetched_within(&self, dir: &Path, sha: &str, bound: Duration) -> Result<Instant> {
        let output = tokio::time::timeout(bound, self.fetch(dir, sha, false))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "a job's depth-1 fetch of {sha} through the cache got no answer within {bound:?}"
                )
            })??;
        ensure!(
            output.status.success(),
            "the fetch of {sha} through the cache failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(Instant::now())
    }

    /// The same depth-1 fetch of `sha` as [`Fixture::fetch`], straight from
    /// GitHub's repository; answers the checkout.
    async fn direct_depth_1(&self, sha: &str) -> Result<PathBuf> {
        let refspec = format!("+{sha}:refs/remotes/origin/main");
        self.direct(&[
            "--no-tags",
            "--prune",
            "--no-recurse-submodules",
            "--depth=1",
            "origin",
            &refspec,
        ])
        .await
    }

    /// Whether `acme/widgets`' mirror holds the commit `sha`.
    async fn mirror_has(&self, sha: &str) -> Result<bool> {
        self.mirror_of_has(WIDGETS, sha).await
    }

    /// Whether `acme/<repo>`'s mirror holds the commit `sha`.
    async fn mirror_of_has(&self, repo: &str, sha: &str) -> Result<bool> {
        let mut command = git(&self.run, &self.mirror(repo));
        command.args(["cat-file", "-e", &format!("{sha}^{{commit}}")]);
        Ok(output(command).await?.status.success())
    }

    /// Waits, at most `bound`, until `acme/widgets`' mirror holds `sha`; an
    /// error saying `what` otherwise.
    async fn until_mirror_has(&self, sha: &str, bound: Duration, what: &str) -> Result<()> {
        self.until_mirror_of_has(WIDGETS, sha, bound, what).await
    }

    /// Waits, at most `bound`, until `acme/<repo>`'s mirror holds `sha`; an
    /// error saying `what` otherwise.
    async fn until_mirror_of_has(
        &self,
        repo: &str,
        sha: &str,
        bound: Duration,
        what: &str,
    ) -> Result<()> {
        let deadline = Instant::now() + bound;
        while !self.mirror_of_has(repo, sha).await? {
            ensure!(Instant::now() < deadline, "{what} within {bound:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    /// Checks out what `dir` fetched and checks it is `sha` of `bare`, every
    /// file of it.
    async fn checked_out(&self, dir: &Path, bare: &Path, sha: &str) -> Result<()> {
        run_git(
            &self.run,
            dir,
            &[
                "checkout",
                "-q",
                "--force",
                "-B",
                "main",
                "refs/remotes/origin/main",
            ],
        )
        .await?;
        let head = run_git(&self.run, dir, &["rev-parse", "HEAD"]).await?;
        ensure!(head == sha, "checked out {head}, not {sha}");
        let tree = run_git(&self.run, dir, &["rev-parse", "HEAD^{tree}"]).await?;
        let expected = run_git(&self.run, bare, &["rev-parse", &format!("{sha}^{{tree}}")]).await?;
        ensure!(
            tree == expected,
            "the tree of {sha} is {tree}, not {expected}"
        );
        let status = run_git(&self.run, dir, &["status", "--porcelain"]).await?;
        ensure!(status.is_empty(), "the checkout is not clean: {status}");
        Ok(())
    }

    /// The git commands the cache ran.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.run.dir.join("git-calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The cache's refreshes of `sha`: a `git fetch` into its want ref.
    fn refreshes(&self, sha: &str) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| {
                call.split_whitespace().any(|word| word == "fetch")
                    && call.contains(&format!("refs/gridops/want/{sha}"))
            })
            .collect()
    }

    fn mirror(&self, repo: &str) -> PathBuf {
        self.root
            .join("mirrors")
            .join("github.com")
            .join(OWNER)
            .join(format!("{repo}.git"))
    }

    /// One upload-pack call for `sha` at depth 1, sent through the cache as
    /// a job holding `token` would send it, without `git`, its body as
    /// `encoding` says; answers GitHub's or the cache's status and body.
    async fn upload_pack(
        &self,
        token: &str,
        repo: &str,
        sha: &str,
        encoding: Encoding,
    ) -> Result<(u16, Vec<u8>)> {
        self.request(token, repo, &fetch_arguments(sha, &["deepen 1"]), encoding)
            .await
    }

    /// One upload-pack `fetch` with `arguments`, sent through the cache as
    /// a job holding `token` would send it, without `git`, its body as
    /// `encoding` says; answers GitHub's or the cache's status and body.
    async fn request(
        &self,
        token: &str,
        repo: &str,
        arguments: &[String],
        encoding: Encoding,
    ) -> Result<(u16, Vec<u8>)> {
        self.request_as(token, repo, arguments, encoding, "git/2.53.0")
            .await
    }

    /// #385: [`Fixture::request`], its body as it is, from a job's `git`
    /// ([`JOB_AGENT`]): what the stand-in GitHub does with a job's fetch
    /// applies to it if it is passed through.
    async fn job_request(
        &self,
        token: &str,
        repo: &str,
        arguments: &[String],
    ) -> Result<(u16, Vec<u8>)> {
        self.request_as(token, repo, arguments, Encoding::Identity, JOB_AGENT)
            .await
    }

    /// [`Fixture::request`], from the `git` whose user agent is `agent`.
    async fn request_as(
        &self,
        token: &str,
        repo: &str,
        arguments: &[String],
        encoding: Encoding,
        agent: &str,
    ) -> Result<(u16, Vec<u8>)> {
        let body = fetch_body(arguments);
        let (body, content_encoding) = match encoding {
            Encoding::Identity => (body, None),
            Encoding::Gzip => {
                let mut gzip =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                gzip.write_all(&body)?;
                (gzip.finish()?, Some("gzip"))
            }
            Encoding::CorruptGzip => (CORRUPT_GZIP.to_vec(), Some("gzip")),
        };
        let ca = fs::read(self.root.join("ca.pem"))?;
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::https(format!(
                "http://{}",
                self.cache.listen_addr()
            ))?)
            .tls_certs_only([reqwest::Certificate::from_pem(&ca)?])
            .timeout(STEP)
            .build()?;
        let mut request = upload_pack_post_as(
            &client,
            format!("https://github.com/{OWNER}/{repo}/git-upload-pack"),
            token,
            agent,
        );
        if let Some(content_encoding) = content_encoding {
            request = request.header("content-encoding", content_encoding);
        }
        let response = request.body(body).send().await?;
        let status = response.status().as_u16();
        Ok((status, response.bytes().await?.to_vec()))
    }

    /// `body` sent to the stand-in GitHub itself, as a job without the
    /// cache would send it; answers GitHub's status and body.
    async fn direct_request(
        &self,
        token: &str,
        repo: &str,
        body: Vec<u8>,
    ) -> Result<(u16, Vec<u8>)> {
        let ca = fs::read(self.run.dir.join("github-ca.pem"))?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .tls_certs_only([reqwest::Certificate::from_pem(&ca)?])
            .timeout(STEP)
            .build()?;
        let response = upload_pack_post(
            &client,
            format!("{}/{OWNER}/{repo}/git-upload-pack", self.upstream),
            token,
        )
        .body(body)
        .send()
        .await?;
        let status = response.status().as_u16();
        Ok((status, response.bytes().await?.to_vec()))
    }

    /// A job's `git fetch` through the cache, as `actions/checkout` runs
    /// it with `args` after `fetch`, in the job's checkout `dir`; it must
    /// succeed.
    async fn checkout_fetch(&self, dir: &Path, args: &[&str]) -> Result<()> {
        let mut command = vec!["-c", "protocol.version=2", "fetch"];
        command.extend_from_slice(args);
        succeed(self.runner_git(dir, &command)).await?;
        Ok(())
    }

    /// The same fetch (`args`) of `acme/widgets` straight from GitHub's
    /// repository, no cache in the way, into a new checkout; answers it.
    async fn direct(&self, args: &[&str]) -> Result<PathBuf> {
        let dir = self
            .run
            .dir
            .join("direct")
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&dir)?;
        run_git(&self.run, &dir, &["init", "-q"]).await?;
        let url = format!("file://{}", self.widgets.bare.display());
        run_git(&self.run, &dir, &["remote", "add", "origin", &url]).await?;
        let mut command = vec!["-c", "protocol.version=2", "fetch"];
        command.extend_from_slice(args);
        run_git(&self.run, &dir, &command).await?;
        Ok(dir)
    }

    /// Checks that the checkout `through` the cache holds what the one
    /// made `direct`ly from GitHub holds: the same refs, the same objects,
    /// the same shallow boundary; and that `git fsck` finds it whole.
    async fn same_result(&self, through: &Path, direct: &Path) -> Result<()> {
        for args in [
            &["for-each-ref", "--format=%(objectname) %(refname)"][..],
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname) %(objecttype)",
            ],
            &["rev-parse", "--is-shallow-repository"],
        ] {
            let got = run_git(&self.run, through, args).await?;
            let expected = run_git(&self.run, direct, args).await?;
            ensure!(
                got == expected,
                "`git {}` gives, through the cache:\n{got}\nand straight from GitHub:\n{expected}",
                args.join(" ")
            );
        }
        let shallow =
            |dir: &Path| fs::read_to_string(dir.join(".git").join("shallow")).unwrap_or_default();
        ensure!(
            shallow(through) == shallow(direct),
            "the shallow boundary through the cache is {:?}, straight from GitHub {:?}",
            shallow(through),
            shallow(direct)
        );
        run_git(&self.run, through, &["fsck", "--no-progress"])
            .await
            .context("`git fsck` finds the checkout made through the cache broken")?;
        Ok(())
    }

    /// Whether `acme/widgets`' mirror is shallow; an error when there is
    /// none.
    async fn mirror_is_shallow(&self) -> Result<bool> {
        let mirror = self.mirror(WIDGETS);
        ensure!(
            mirror.join("HEAD").is_file(),
            "there is no mirror at {}",
            mirror.display()
        );
        let shallow = run_git(
            &self.run,
            &mirror,
            &["rev-parse", "--is-shallow-repository"],
        )
        .await?;
        Ok(shallow == "true")
    }

    /// Whether GitHub got an upload-pack call with exactly `body`, since
    /// its `mark`th request.
    fn github_got(&self, mark: usize, body: &[u8]) -> bool {
        lock(&self.github.seen)
            .get(mark..)
            .unwrap_or_default()
            .iter()
            .any(|seen| seen.path.ends_with("/git-upload-pack") && !seen.gzip && seen.body == body)
    }

    /// Repeats a job's fetch (`args` after `fetch`) of `acme/widgets`, each
    /// time in a new checkout, until the mirror answers one: no upload-pack
    /// fetch reaches GitHub for it. Until the mirror is verified (#315), a
    /// history fetch is passed through to GitHub. Every fetch must succeed.
    /// Answers the checkout the mirror served.
    async fn until_served(&self, args: &[&str]) -> Result<PathBuf> {
        let deadline = Instant::now() + STEP;
        loop {
            let dir = self.client(ADMIN, WIDGETS).await?;
            let reached = self.github.fetch_calls();
            self.checkout_fetch(&dir, args).await?;
            if self.github.fetch_calls() == reached {
                return Ok(dir);
            }
            ensure!(
                Instant::now() < deadline,
                "for {STEP:?} the mirror answered none of these fetches: `git fetch {}`; each went to GitHub",
                args.join(" ")
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// The agent restarted (#385): a new cache over the same state, which
    /// knows nothing the old one knew; jobs reach the new one from now on.
    async fn restart(&mut self) -> Result<()> {
        self.restart_with(|config| config).await
    }

    /// [`Fixture::restart`], the new cache configured by `configure` as well.
    async fn restart_with(
        &mut self,
        configure: impl FnOnce(git_cache::Config) -> git_cache::Config,
    ) -> Result<()> {
        let config = git_cache::Config::new(self.root.clone(), "127.0.0.1:0".parse()?)
            .with_upstream(&self.upstream, Some(self.run.dir.join("github-ca.pem")));
        self.cache = git_cache::start(configure(config)).await?;
        self.environment = runner_environment(&self.cache.runner_args())?;
        Ok(())
    }

    /// Waits, at most [`SOON`], for `acme/widgets`'s mirror to record a
    /// passing check (`gridops-verified`, #385).
    async fn until_verified_recorded(&self) -> Result<()> {
        let marker = self.mirror(WIDGETS).join("gridops-verified");
        let deadline = Instant::now() + SOON;
        while !marker.is_file() {
            ensure!(
                Instant::now() < deadline,
                "the mirror recorded no passing check within {SOON:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }

    /// Makes the cache's `upload-pack` and `pack-objects` wait ([`HOLD`]).
    fn hold_pack_making(&self) -> Result<()> {
        fs::write(self.run.dir.join(HOLD), "")?;
        Ok(())
    }

    fn release_pack_making(&self) -> Result<()> {
        fs::remove_file(self.run.dir.join(HOLD))?;
        Ok(())
    }

    /// The `upload-pack` and `pack-objects` calls the cache made after its
    /// first `mark` git calls.
    fn pack_making_since(&self, mark: usize) -> Vec<String> {
        self.calls()
            .into_iter()
            .skip(mark)
            .filter(|call| {
                call.split_whitespace()
                    .any(|word| PACK_MAKING.contains(&word))
            })
            .collect()
    }

    /// A mirror of `acme/widgets` at the cache's path for it, as the build
    /// before #315 created one (`Store::create`'s config) and as an agent
    /// restarted over it finds it: each of `objects` fetched from GitHub's
    /// repository with its whole history, under its want ref.
    async fn plant_mirror(&self, objects: &[String]) -> Result<PathBuf> {
        let mirror = self.mirror(WIDGETS);
        fs::create_dir_all(&mirror)?;
        run_git(&self.run, &mirror, &["init", "-q", "--bare"]).await?;
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(mirror.join("config"))?;
        config.write_all(
            b"[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n[uploadpack]\n\tallowAnySHA1InWant = true\n",
        )?;
        drop(config);
        let url = format!("file://{}", self.widgets.bare.display());
        let refspecs: Vec<String> = objects
            .iter()
            .map(|sha| format!("+{sha}:refs/gridops/want/{sha}"))
            .collect();
        let mut args = vec!["fetch", "--quiet", "--no-tags", url.as_str()];
        args.extend(refspecs.iter().map(String::as_str));
        run_git(&self.run, &mirror, &args).await?;
        Ok(mirror)
    }

    /// Every object GitHub's `acme/widgets` has a branch or tag at.
    async fn tips(&self) -> Result<Vec<String>> {
        let listed = run_git(
            &self.run,
            &self.widgets.bare,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/heads",
                "refs/tags",
            ],
        )
        .await?;
        Ok(listed.lines().map(str::to_owned).collect())
    }

    /// Removes `sha` from the mirror at `mirror`, which keeps everything
    /// else: its packs are unpacked into loose objects first.
    async fn drop_object(&self, mirror: &Path, sha: &str) -> Result<()> {
        let packs = mirror.join("objects").join("pack");
        for entry in fs::read_dir(&packs)? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "pack") {
                continue;
            }
            let moved = self.run.dir.join(format!("{}.pack", uuid::Uuid::new_v4()));
            fs::rename(&path, &moved)?;
            let mut unpack = git(&self.run, mirror);
            unpack
                .args(["unpack-objects", "-q"])
                .stdin(std::process::Stdio::from(fs::File::open(&moved)?));
            succeed(unpack).await?;
            fs::remove_file(&moved)?;
        }
        // What is left indexes the packs moved away.
        for entry in fs::read_dir(&packs)? {
            fs::remove_file(entry?.path())?;
        }
        let (directory, file) = sha.split_at(2);
        fs::remove_file(mirror.join("objects").join(directory).join(file))
            .context(format!("{sha} is not a loose object of the mirror"))?;
        Ok(())
    }

    /// The bitmaps (`*.bitmap`: a pack's or a multi-pack-index's) in the
    /// mirror at `mirror`.
    fn bitmaps(mirror: &Path) -> Result<Vec<PathBuf>> {
        Ok(fs::read_dir(mirror.join("objects").join("pack"))?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "bitmap")
            })
            .collect())
    }

    /// Whether the mirror at `mirror` has a bitmap that leaves out history
    /// it holds: what `rev-list --objects --all` lists with it and without
    /// it differs.
    async fn stale_bitmap(&self, mirror: &Path) -> Result<bool> {
        let without = run_git(&self.run, mirror, &["rev-list", "--objects", "--all"]).await?;
        let with = run_git(
            &self.run,
            mirror,
            &["rev-list", "--objects", "--all", "--use-bitmap-index"],
        )
        .await?;
        Ok(without.lines().count() != with.lines().count())
    }

    /// Gives the whole mirror at `mirror` a `kind` bitmap written while it
    /// looked shallow at its want refs' commits, as a gc while it was
    /// shallow writes one: the history behind those commits is left out of
    /// it, though every object stays in the mirror.
    async fn plant_stale_bitmap(&self, mirror: &Path, kind: Bitmap) -> Result<()> {
        let boundary = run_git(
            &self.run,
            mirror,
            &["rev-list", "--no-walk", "--glob=refs/gridops/want/*"],
        )
        .await?;
        fs::write(mirror.join("shallow"), format!("{boundary}\n"))?;
        let repack = match kind {
            Bitmap::Pack => run_git(&self.run, mirror, &["repack", "-A", "-d", "-q", "-b"]).await,
            Bitmap::MultiPackIndex => {
                run_git(
                    &self.run,
                    mirror,
                    &[
                        "-c",
                        "repack.writeBitmaps=false",
                        "repack",
                        "-A",
                        "-d",
                        "-q",
                        "--write-midx",
                        "-b",
                    ],
                )
                .await
            }
        };
        fs::remove_file(mirror.join("shallow"))?;
        repack?;
        ensure!(
            self.stale_bitmap(mirror).await?,
            "the premise is wrong: the {kind:?} bitmap planted in {} leaves out no history",
            mirror.display()
        );
        Ok(())
    }

    /// `key` of the mirror at `mirror`'s config as a boolean, `None` when it
    /// is not set.
    async fn config_bool(&self, mirror: &Path, key: &str) -> Result<Option<String>> {
        let mut command = git(&self.run, mirror);
        command.args(["config", "--type=bool", "--get", key]);
        let output = output(command).await?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
    }

    /// #315 AC1, then AC2, for `acme/widgets`' mirror, which the check must
    /// fail: a job's full fetch (`full` after `fetch`) gets GitHub's
    /// complete answer, the same as `direct`, not the mirror's; the cache warns that verifying the
    /// mirror failed, naming `missing` when given (the first missing
    /// object); and a later full fetch is served from the rebuilt mirror
    /// and is whole.
    async fn passed_through_then_rebuilt(
        &self,
        captured: &Captured,
        full: &[&str],
        direct: &Path,
        missing: Option<&str>,
    ) -> Result<()> {
        let reached = self.github.fetch_calls();
        let first = self.client(ADMIN, WIDGETS).await?;
        self.checkout_fetch(&first, full).await?;
        ensure!(
            self.github.fetch_calls() > reached,
            "the full fetch never reached GitHub: the mirror the check must fail answered it"
        );
        self.same_result(&first, direct).await?;
        captured
            .warning(
                "that verifying acme/widgets' mirror failed (naming the repository and the first missing object)",
                |line| {
                    line.contains(&format!("{OWNER}/{WIDGETS}"))
                        && line.to_lowercase().contains("verif")
                        && missing.is_none_or(|sha| line.contains(sha))
                },
            )
            .await?;
        let served = self.until_served(full).await?;
        self.same_result(&served, direct).await
    }
}

/// What kind of bitmap [`Fixture::plant_stale_bitmap`] plants.
#[derive(Clone, Copy, Debug)]
enum Bitmap {
    /// A pack's `pack-<hash>.bitmap`, as `git gc` writes in a bare
    /// repository by default.
    Pack,
    /// A multi-pack-index's `multi-pack-index-<hash>.bitmap`.
    MultiPackIndex,
}

/// A protocol v2 upload-pack POST to `url`, with `token` as checkout sends
/// it.
fn upload_pack_post(client: &reqwest::Client, url: String, token: &str) -> reqwest::RequestBuilder {
    upload_pack_post_as(client, url, token, "git/2.53.0")
}

/// [`upload_pack_post`], from the `git` whose user agent is `agent`.
fn upload_pack_post_as(
    client: &reqwest::Client,
    url: String,
    token: &str,
    agent: &str,
) -> reqwest::RequestBuilder {
    client
        .post(url)
        .header("content-type", "application/x-git-upload-pack-request")
        .header("accept", "application/x-git-upload-pack-result")
        .header("git-protocol", "version=2")
        .header("user-agent", agent)
        .header("authorization", format!("basic {}", credential(token)))
}

/// The arguments of a fetch of `sha`, as git sends them, with `extra`
/// before the `want`.
fn fetch_arguments(sha: &str, extra: &[&str]) -> Vec<String> {
    ["thin-pack", "no-progress", "ofs-delta"]
        .iter()
        .chain(extra)
        .map(|argument| (*argument).to_owned())
        .chain([format!("want {sha}"), "done".to_owned()])
        .collect()
}

/// A protocol v2 `fetch` request with `arguments`, as git sends it.
fn fetch_body(arguments: &[String]) -> Vec<u8> {
    let pkt = |line: &str| format!("{:04x}{line}", line.len() + 4);
    let mut body = [
        pkt("command=fetch"),
        pkt("agent=git/2.53.0"),
        pkt("object-format=sha1"),
        "0001".to_owned(),
    ]
    .concat();
    for argument in arguments {
        body.push_str(&pkt(&format!("{argument}\n")));
    }
    body.push_str("0000");
    body.into_bytes()
}

/// How [`Fixture::upload_pack`] sends its request body.
#[derive(Clone, Copy, Debug)]
enum Encoding {
    /// As it is.
    Identity,
    /// Gzipped, with `Content-Encoding: gzip`, as git sends a request over
    /// 1 KiB.
    Gzip,
    /// [`CORRUPT_GZIP`], with `Content-Encoding: gzip`.
    CorruptGzip,
}

/// Every regular file under `root`, once the cache's background work there
/// has finished. A mirror being created (`.creating-*`) or verified
/// (`.verifying-*`) is a directory the cache removes when it is done, so a
/// walk during that work races it (#320). Waits up to [`SOON`] for none to be
/// left, then walks; an entry that still vanishes mid-walk is skipped, since
/// it no longer holds anything.
async fn settled_files_under(root: &Path) -> Result<Vec<PathBuf>> {
    let deadline = Instant::now() + SOON;
    loop {
        let (files, directories) = walk(root)?;
        let busy = directories
            .iter()
            .any(|directory| in_background_work(root, directory));
        if !busy {
            return Ok(files);
        }
        ensure!(
            Instant::now() < deadline,
            "the cache's background work under {} did not finish within {SOON:?}",
            root.display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether `path` is, or is inside, a mirror the cache is still creating or
/// verifying.
fn in_background_work(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative.components().any(|component| {
            let name = component.as_os_str().to_string_lossy();
            name.starts_with(".creating-") || name.starts_with(".verifying-")
        })
    })
}

/// The contents of `file`, or `None` if it was removed before it was read.
fn read_unless_gone(file: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(file) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The regular files and the directories under `root`; an entry removed while
/// it is walked is skipped.
fn walk(root: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if kind.is_dir() {
                directories.push(entry.path());
                pending.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    Ok((files, directories))
}

/// More of `acme/widgets`, for the fetches beyond depth 1.
struct History {
    /// `main`'s commits, oldest first: the fixture's two, then two more.
    main: Vec<String>,
    /// `main`'s head, which the annotated tag `v1` points at.
    head: String,
}

/// Grows `acme/widgets` to four commits on `main` holding eight files (so a
/// commit that changes one file is a small part of a snapshot), a branch
/// `feature` with a commit of its own off `main`'s second, a lightweight
/// tag `v0` on `main`'s third commit and an annotated tag `v1` on its head.
async fn history(fixture: &Fixture) -> Result<History> {
    let (run, widgets) = (&fixture.run, &fixture.widgets);
    let work = &widgets.work;
    let bare = widgets.bare.to_string_lossy().into_owned();
    for index in 0..6 {
        fs::write(
            work.join(format!("module-{index}.txt")),
            format!("module {index}\n"),
        )?;
    }
    let mut main = fixture.commits.clone();
    main.push(commit(run, widgets, "two").await?);
    main.push(commit(run, widgets, "three").await?);
    let head = main[3].clone();

    run_git(run, work, &["switch", "-q", "-c", "feature", &main[1]]).await?;
    fs::write(work.join("feature.txt"), "feature\n")?;
    run_git(run, work, &["add", "-A"]).await?;
    run_git(run, work, &["commit", "-q", "-m", "feature"]).await?;
    run_git(run, work, &["push", "-q", &bare, "HEAD:refs/heads/feature"]).await?;
    run_git(run, work, &["switch", "-q", "main"]).await?;

    run_git(run, work, &["tag", "v0", &main[2]]).await?;
    run_git(run, work, &["tag", "-a", "v1", "-m", "release one", &head]).await?;
    run_git(
        run,
        work,
        &["push", "-q", &bare, "refs/tags/v0", "refs/tags/v1"],
    )
    .await?;
    Ok(History { main, head })
}

/// GitHub's refs of pull request #7 on `acme/widgets`: `refs/pull/7/head`, a
/// commit off `main`'s third, and `refs/pull/7/merge`, its merge into
/// `main`'s head, which no branch reaches. Answers the merge commit.
async fn pull_request(fixture: &Fixture, history: &History) -> Result<String> {
    let (run, work) = (&fixture.run, &fixture.widgets.work);
    let bare = fixture.widgets.bare.to_string_lossy().into_owned();
    run_git(run, work, &["switch", "-q", "-c", "pr-7", &history.main[2]]).await?;
    fs::write(work.join("pull-request.txt"), "pull request 7\n")?;
    run_git(run, work, &["add", "-A"]).await?;
    run_git(run, work, &["commit", "-q", "-m", "pull request 7"]).await?;
    run_git(run, work, &["push", "-q", &bare, "HEAD:refs/pull/7/head"]).await?;
    run_git(run, work, &["switch", "-q", "--detach", &history.head]).await?;
    run_git(
        run,
        work,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge pull request #7",
            "pr-7",
        ],
    )
    .await?;
    let merge = run_git(run, work, &["rev-parse", "HEAD"]).await?;
    run_git(run, work, &["push", "-q", &bare, "HEAD:refs/pull/7/merge"]).await?;
    run_git(run, work, &["switch", "-q", "main"]).await?;
    Ok(merge)
}

/// AC3: a depth-1 fetch of a commit the cache doesn't have fills the mirror
/// with one refresh (`git fetch` into `refs/gridops/want/<sha>`) and returns
/// the right tree; the next job's fetch of it is served from the mirror, so
/// no upload-pack call for it reaches GitHub.
#[tokio::test]
async fn a_shallow_fetch_is_served_from_the_mirror_and_its_repeat_never_reaches_github()
-> Result<()> {
    let Some(run) =
        rerun("a_shallow_fetch_is_served_from_the_mirror_and_its_repeat_never_reaches_github")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let sha = fixture.commits[1].clone();

    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&first, &sha, false).await?;
    fixture
        .checked_out(&first, &fixture.widgets.bare, &sha)
        .await?;
    let shallow = run_git(
        &fixture.run,
        &first,
        &["rev-parse", "--is-shallow-repository"],
    )
    .await?;
    ensure!(shallow == "true", "a depth-1 fetch gave a full history");
    let refreshes = fixture.refreshes(&sha);
    ensure!(
        refreshes.len() == 1,
        "expected one refresh of {sha}, got {refreshes:?}\nall the cache's git calls: {:?}",
        fixture.calls()
    );
    let mirror = fixture.mirror(WIDGETS);
    run_git(
        &fixture.run,
        &mirror,
        &["cat-file", "-e", &format!("{sha}^{{commit}}")],
    )
    .await
    .context(format!(
        "{sha} is not in the mirror at {}",
        mirror.display()
    ))?;
    let bare = run_git(
        &fixture.run,
        &mirror,
        &["rev-parse", "--is-bare-repository"],
    )
    .await?;
    ensure!(
        bare == "true",
        "the mirror at {} is not bare",
        mirror.display()
    );

    let reached = fixture.github.fetches(&sha);
    ensure!(reached > 0, "the refresh never asked GitHub for {sha}");
    // Another job, another token that reads the repository.
    let second = fixture.client(READER, WIDGETS).await?;
    fixture.fetched(&second, &sha, false).await?;
    fixture
        .checked_out(&second, &fixture.widgets.bare, &sha)
        .await?;
    ensure!(
        fixture.github.fetches(&sha) == reached,
        "the second fetch of {sha} reached GitHub ({} upload-pack calls for it, {reached} before)",
        fixture.github.fetches(&sha)
    );
    ensure!(
        fixture.refreshes(&sha).len() == 1,
        "the second fetch refreshed the mirror again: {:?}",
        fixture.refreshes(&sha)
    );
    Ok(())
}

/// AC3: refs always come from GitHub, so a commit pushed after the mirror was
/// filled is listed at once, and its fetch (a commit the mirror lacks) is
/// refreshed and returns the new tree.
#[tokio::test]
async fn a_commit_pushed_after_the_mirror_was_filled_is_fetched_and_refs_are_never_stale()
-> Result<()> {
    let Some(run) =
        rerun("a_commit_pushed_after_the_mirror_was_filled_is_fetched_and_refs_are_never_stale")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let old = fixture.commits[1].clone();
    let client = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&client, &old, false).await?;

    let new = commit(&fixture.run, &fixture.widgets, "two").await?;
    let listed =
        succeed(fixture.runner_git(&client, &["ls-remote", "origin", "refs/heads/main"])).await?;
    ensure!(
        listed.starts_with(&new),
        "ls-remote through the cache listed {listed:?}, not the pushed {new}"
    );

    fixture.fetched(&client, &new, false).await?;
    fixture
        .checked_out(&client, &fixture.widgets.bare, &new)
        .await?;
    let notes = fs::read_to_string(client.join("notes.txt"))?;
    ensure!(notes == "two\n", "the checkout has notes {notes:?}");
    ensure!(
        fixture.refreshes(&new).len() == 1,
        "expected one refresh of the new commit, got {:?}",
        fixture.refreshes(&new)
    );
    Ok(())
}

/// AC3: before serving from a mirror the cache asks GitHub whether the job's
/// token may read the repository, and relays a refusal as GitHub gave it: a
/// token GitHub doesn't know gets 401, a token for another repository gets
/// 404, even for a mirror that holds the commit and after that token was
/// accepted for a different repository. Neither gets a pack.
#[tokio::test]
async fn a_token_github_refuses_is_refused_as_github_answers_and_nothing_comes_from_the_mirror()
-> Result<()> {
    let Some(run) = rerun(
        "a_token_github_refuses_is_refused_as_github_answers_and_nothing_comes_from_the_mirror",
    )?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let sha = fixture.commits[1].clone();
    let widgets = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&widgets, &sha, false).await?;
    let secret = fixture.client(ADMIN, SECRET).await?;
    fixture.fetched(&secret, &fixture.secret, false).await?;
    // READER is now known good for acme/widgets.
    let reader = fixture.client(READER, WIDGETS).await?;
    fixture.fetched(&reader, &sha, false).await?;

    // The request is one the cache serves: with a token that may read it, a
    // pack, and GitHub is not asked for the objects.
    let reached = fixture.github.fetches(&sha);
    let (status, body) = fixture
        .upload_pack(ADMIN, WIDGETS, &sha, Encoding::Identity)
        .await?;
    ensure!(
        status == 200 && contains(&body, b"packfile"),
        "the cache did not serve the depth-1 fetch: {status} {}",
        String::from_utf8_lossy(&body)
    );
    ensure!(
        fixture.github.fetches(&sha) == reached,
        "a fetch the mirror can serve reached GitHub"
    );

    for (token, repo, sha, expected) in [
        (REVOKED, WIDGETS, sha.as_str(), 401),
        (READER, SECRET, fixture.secret.as_str(), 404),
    ] {
        let (status, body) = fixture
            .upload_pack(token, repo, sha, Encoding::Identity)
            .await?;
        ensure!(
            status == expected,
            "GitHub answers {expected} for {repo} with this token; the cache answered {status}: {}",
            String::from_utf8_lossy(&body)
        );
        ensure!(
            !contains(&body, b"packfile"),
            "the cache served {OWNER}/{repo} to a token GitHub refuses"
        );
    }
    Ok(())
}

/// #311 AC7 (this replaces #297's test that a full fetch passes through,
/// which AC1 reverses): a fetch the cache doesn't recognise, and a fetch of
/// a commit neither the mirror nor GitHub has, go to GitHub exactly as
/// sent, and the job gets exactly GitHub's answer, as without the cache.
/// The control is the same full fetch, without the unknown argument, of a
/// commit the full mirror holds: the mirror answers it, so a pass-through
/// is down to the argument or the miss, not to the fetch's shape.
#[tokio::test]
async fn an_unrecognised_fetch_and_a_real_miss_pass_through_and_get_githubs_answer() -> Result<()> {
    let Some(run) =
        rerun("an_unrecognised_fetch_and_a_real_miss_pass_through_and_get_githubs_answer")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let sha = fixture.commits[1].clone();
    let client = fixture.client(ADMIN, WIDGETS).await?;
    fixture
        .checkout_fetch(
            &client,
            &[
                "--prune",
                "--no-recurse-submodules",
                "origin",
                ALL_BRANCHES,
                ALL_TAGS,
            ],
        )
        .await?;
    // #315: a history fetch is served once the whole mirror is verified.
    fixture.until_served(&FULL).await?;

    let reached = fixture.github.fetch_calls();
    let (status, body) = fixture
        .request(
            ADMIN,
            WIDGETS,
            &fetch_arguments(&sha, &[]),
            Encoding::Identity,
        )
        .await?;
    ensure!(
        status == 200 && contains(&body, b"packfile"),
        "the cache did not answer the control, a full fetch of {sha}, with a pack: {status} {}",
        String::from_utf8_lossy(&body)
    );
    ensure!(
        fixture.github.fetch_calls() == reached,
        "the control, a full fetch of {sha} after a full checkout, reached GitHub: the mirror did not answer it"
    );

    for (what, arguments) in [
        (
            "a fetch with an argument the cache doesn't know",
            fetch_arguments(&sha, &[UNKNOWN_ARGUMENT]),
        ),
        (
            "a fetch of a commit neither the mirror nor GitHub has",
            fetch_arguments(NOWHERE, &[]),
        ),
    ] {
        let sent = fetch_body(&arguments);
        let mark = lock(&fixture.github.seen).len();
        let through = fixture
            .request(ADMIN, WIDGETS, &arguments, Encoding::Identity)
            .await?;
        ensure!(
            fixture.github_got(mark, &sent),
            "{what} never reached GitHub as it was sent; the cache answered {}: {}",
            through.0,
            String::from_utf8_lossy(&through.1)
        );
        let direct = fixture.direct_request(ADMIN, WIDGETS, sent).await?;
        ensure!(
            through == direct,
            "{what}: through the cache the job got {} {:?}; straight from GitHub {} {:?}",
            through.0,
            String::from_utf8_lossy(&through.1),
            direct.0,
            String::from_utf8_lossy(&direct.1)
        );
    }
    Ok(())
}

/// AC4: jobs that fetch one missing commit at the same time wait for the one
/// refresh in flight and are then served from the mirror: one `git fetch`
/// for the commit, not one per job, and not a pass-through each.
#[tokio::test]
async fn concurrent_fetches_of_one_missing_commit_share_one_refresh() -> Result<()> {
    const JOBS: usize = 6;
    let Some(run) = rerun("concurrent_fetches_of_one_missing_commit_share_one_refresh")? else {
        return Ok(());
    };
    let fixture = Arc::new(fixture(run).await?);
    let sha = fixture.commits[1].clone();
    // GitHub takes two seconds over the commit's objects, so every job asks
    // while the first refresh is still running.
    *lock(&fixture.github.slow) = Some(sha.clone());
    let mut clients = Vec::new();
    for _ in 0..JOBS {
        clients.push(fixture.client(ADMIN, WIDGETS).await?);
    }
    let mut jobs = tokio::task::JoinSet::new();
    for client in clients {
        let fixture = Arc::clone(&fixture);
        let sha = sha.clone();
        jobs.spawn(async move {
            fixture.fetched(&client, &sha, false).await?;
            fixture
                .checked_out(&client, &fixture.widgets.bare, &sha)
                .await
        });
    }
    while let Some(job) = jobs.join_next().await {
        job??;
    }
    let refreshes = fixture.refreshes(&sha);
    ensure!(
        refreshes.len() == 1,
        "{JOBS} concurrent fetches caused {} refreshes: {refreshes:?}",
        refreshes.len()
    );
    let reached = fixture.github.fetches(&sha);
    ensure!(
        reached < JOBS,
        "{reached} upload-pack calls for {sha} reached GitHub for {JOBS} jobs: they were passed through, not served"
    );
    Ok(())
}

/// A refresh whose transfer from GitHub stalls (no bytes for the stall
/// limit) is given up by `git` and the fetch that waited on it is passed
/// through to GitHub at once, instead of waiting until the connection is
/// reset: on the lossy host on 2026-12-10 a checkout waited 30 minutes that way. The
/// cache warns that the refresh failed.
#[tokio::test]
async fn a_refresh_that_stalls_is_given_up_and_the_fetch_passed_through() -> Result<()> {
    let Some(run) = rerun("a_refresh_that_stalls_is_given_up_and_the_fetch_passed_through")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    // The refresh is tried three times, and each of them stalls: with the
    // default waits of 2 s and 8 s between them, the cache alone would take
    // most of `SOON`.
    let fixture = fixture_with(run, |config| {
        config
            .with_stall_limit(STALL_LIMIT)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    // GitHub holds the cache's refresh and sends nothing, and the test never
    // lets it go: only the stall limit can end it within `SOON`, since the
    // request-path limit is its 60 s default.
    *lock(&fixture.github.stall) = Some(Stall {
        sha: sha.clone(),
        plan: vec![Treatment::Hold],
        taken: 0,
    });
    let job = fixture.client(ADMIN, WIDGETS).await?;
    tokio::time::timeout(SOON, fixture.fetched(&job, &sha, false))
        .await
        .context(format!(
            "the fetch got no answer within {SOON:?} while the refresh's transfer was stalled: the cache waited for it"
        ))??;
    fixture
        .checked_out(&job, &fixture.widgets.bare, &sha)
        .await?;
    ensure!(
        fixture.github.fetches(&sha) >= 2,
        "GitHub got {} fetch(es) of {sha}: the stalled refresh and then the pass-through were expected",
        fixture.github.fetches(&sha)
    );
    captured
        .warning("that the stalled refresh failed", |line| {
            line.contains("refreshing") && line.contains("failed")
        })
        .await?;
    // The stall limit is set on the refresh's `git fetch` only (its
    // environment), never in the mirror's config, where serving would read it.
    let mirror = git_cache::mirror_path(&fixture.root, OWNER, WIDGETS)
        .context("acme/widgets has no mirror path")?;
    let mut config_list = git(&fixture.run, &mirror);
    config_list.args(["config", "--local", "--list"]);
    let config = succeed(config_list).await?.to_lowercase();
    ensure!(
        !config.contains("lowspeed"),
        "the stall limit was written into the mirror's config:\n{config}"
    );
    Ok(())
}

/// AC6: the job's token is never in a log line, in the arguments of a child
/// the cache runs, or in a file the cache writes, whatever it did with it:
/// a refresh, a served fetch, a refusal, a full fetch (from #311 a refresh
/// of the whole history, then served) and a pass-through.
#[tokio::test]
async fn no_token_reaches_a_log_line_a_childs_arguments_or_a_file() -> Result<()> {
    let Some(run) = rerun("no_token_reaches_a_log_line_a_childs_arguments_or_a_file")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture(run).await?;
    let sha = fixture.commits[1].clone();
    let refreshed = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&refreshed, &sha, false).await?;
    let served = fixture.client(READER, WIDGETS).await?;
    fixture.fetched(&served, &sha, false).await?;
    let (status, _) = fixture
        .upload_pack(REVOKED, WIDGETS, &sha, Encoding::Identity)
        .await?;
    ensure!(status == 401, "a revoked token got {status}");
    let full = fixture.client(READER, WIDGETS).await?;
    fixture.fetched(&full, &sha, true).await?;
    // A fetch the cache doesn't recognise, which it passes through.
    let arguments = fetch_arguments(&sha, &[UNKNOWN_ARGUMENT]);
    let mark = lock(&fixture.github.seen).len();
    fixture
        .request(READER, WIDGETS, &arguments, Encoding::Identity)
        .await?;
    ensure!(
        fixture.github_got(mark, &fetch_body(&arguments)),
        "the fetch with an unknown argument never reached GitHub, so there is no pass-through to check"
    );

    let refreshes = fixture.refreshes(&sha);
    ensure!(
        !refreshes.is_empty(),
        "no refresh was recorded, so there is no refresh command to check"
    );
    let secrets: Vec<String> = [ADMIN, READER, REVOKED]
        .into_iter()
        .flat_map(|token| [token.to_owned(), credential(token)])
        .collect();
    for secret in &secrets {
        for call in fixture.calls() {
            ensure!(
                !call.contains(secret.as_str()),
                "a token is in the arguments of the cache's `git {call}`"
            );
        }
        for file in settled_files_under(&fixture.root).await? {
            let Some(bytes) = read_unless_gone(&file)? else {
                continue;
            };
            ensure!(
                !contains(&bytes, secret.as_bytes()),
                "a token is in {}",
                file.display()
            );
        }
        let lines = captured.lines();
        ensure!(
            !lines.contains(secret.as_str()),
            "a token is in the log:\n{lines}"
        );
    }
    Ok(())
}

/// #320: the token scan above runs once the cache's background work has
/// finished, so this covers the mirror that work builds while it exists.
/// While the check of a mirror made whole is held, the `.verifying-*` mirror
/// it builds holds no token: not in any of its files, its config, its
/// remotes, or a credential helper or extra header.
#[tokio::test]
async fn a_mirror_being_verified_holds_no_token() -> Result<()> {
    let Some(run) = rerun("a_mirror_being_verified_holds_no_token")? else {
        return Ok(());
    };
    // The fetch waits for the held check no longer than this (#385).
    let fixture = fixture_with(run, |config| {
        config.with_request_refresh_limit(Duration::from_secs(3))
    })
    .await?;
    let history = history(&fixture).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &history.head, false).await?;

    fixture.hold_pack_making()?;
    let job = fixture.client(READER, WIDGETS).await?;
    tokio::time::timeout(SOON, fixture.checkout_fetch(&job, &FULL))
        .await
        .context(format!(
            "the history fetch that makes the mirror whole got no answer within {SOON:?} while the check was held"
        ))??;
    let deadline = Instant::now() + SOON;
    let verifying = loop {
        let found = walk(&fixture.root)?.1.into_iter().find(|directory| {
            directory
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".verifying-"))
        });
        if let Some(directory) = found {
            break directory;
        }
        ensure!(
            Instant::now() < deadline,
            "no mirror was being verified within {SOON:?} of the history fetch that made it whole, so there is nothing to check"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let secrets: Vec<String> = [ADMIN, READER, REVOKED]
        .into_iter()
        .flat_map(|token| [token.to_owned(), credential(token)])
        .collect();
    let mut config_list = git(&fixture.run, &verifying);
    config_list.args(["config", "--local", "--list"]);
    let config = succeed(config_list).await?;
    let mut remote_list = git(&fixture.run, &verifying);
    remote_list.args(["remote", "-v"]);
    let remotes = succeed(remote_list).await?;
    for key in ["credential.", "http.extraheader", ".extraheader="] {
        ensure!(
            !config.to_lowercase().contains(key),
            "the mirror being verified at {} configures `{key}`:\n{config}",
            verifying.display()
        );
    }
    for secret in &secrets {
        for file in walk(&verifying)?.0 {
            let Some(bytes) = read_unless_gone(&file)? else {
                continue;
            };
            ensure!(
                !contains(&bytes, secret.as_bytes()),
                "a token is in {} while the mirror is being verified",
                file.display()
            );
        }
        ensure!(
            !config.contains(secret.as_str()) && !remotes.contains(secret.as_str()),
            "a token is in the config or remotes of the mirror being verified at {}",
            verifying.display()
        );
    }

    fixture.release_pack_making()?;
    settled_files_under(&fixture.root).await?;
    Ok(())
}

/// AC5: a mirror's path is built only from names in GitHub's character set,
/// without `..`, so a request cannot name a path outside the cache.
#[test]
fn owner_and_repository_names_outside_githubs_character_set_are_refused() -> Result<()> {
    let root = Path::new("/var/lib/gridops-agent/git-cache");
    for (owner, repo) in [
        ("acme", "widgets"),
        ("Performant-Labs", "aftersight"),
        ("octo-org", ".github"),
        ("o1", "my_repo.v2"),
    ] {
        let path = git_cache::mirror_path(root, owner, repo)
            .context(format!("{owner}/{repo} was refused"))?;
        ensure!(
            path == root
                .join("mirrors")
                .join("github.com")
                .join(owner)
                .join(format!("{repo}.git")),
            "{owner}/{repo} is mirrored at {}",
            path.display()
        );
    }
    for (owner, repo) in [
        ("", "widgets"),
        (".", "widgets"),
        ("..", "widgets"),
        ("a/b", "widgets"),
        ("a\\b", "widgets"),
        ("a b", "widgets"),
        ("a%2Fb", "widgets"),
        ("ünï", "widgets"),
        ("acme", ""),
        ("acme", "."),
        ("acme", ".."),
        ("acme", "wid..gets"),
        ("acme", "../widgets"),
        ("acme", "a/b"),
        ("acme", "a\\b"),
        ("acme", "a b"),
        ("acme", "%2e%2e"),
        ("acme", "a\nb"),
        ("acme", "a\0b"),
    ] {
        ensure!(
            git_cache::mirror_path(root, owner, repo).is_none(),
            "{owner:?}/{repo:?} was not refused"
        );
    }
    Ok(())
}

/// #303 AC5: git gzips an upload-pack request over 1 KiB, which is every
/// runner with a long history (many `have` lines). Such a request is served
/// from the mirror just as an uncompressed one is: GitHub is not asked for
/// the objects. A body that claims gzip and isn't goes to GitHub exactly as
/// it came, for GitHub to answer.
#[tokio::test]
async fn a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent()
-> Result<()> {
    let Some(run) = rerun(
        "a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent",
    )?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let sha = fixture.commits[1].clone();
    let client = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&client, &sha, false).await?;

    // The uncompressed request is the control: if it isn't served either,
    // the fault is not in the gzip path.
    for encoding in [Encoding::Identity, Encoding::Gzip] {
        // Every gzipped upload-pack call GitHub gets counts as a fetch.
        let reached = fixture.github.fetches(&sha);
        let (status, body) = fixture.upload_pack(ADMIN, WIDGETS, &sha, encoding).await?;
        ensure!(
            status == 200 && contains(&body, b"packfile"),
            "the cache did not answer the {encoding:?} depth-1 fetch with a pack: {status} {}",
            String::from_utf8_lossy(&body)
        );
        ensure!(
            fixture.github.fetches(&sha) == reached,
            "the {encoding:?} depth-1 fetch the mirror holds reached GitHub"
        );
    }

    let seen = lock(&fixture.github.seen).len();
    let (status, body) = fixture
        .upload_pack(ADMIN, WIDGETS, &sha, Encoding::CorruptGzip)
        .await?;
    let passed = lock(&fixture.github.seen)[seen..].iter().any(|seen| {
        seen.path.ends_with("/git-upload-pack") && seen.gzip && seen.body == CORRUPT_GZIP
    });
    ensure!(
        passed,
        "the corrupt gzip request never reached GitHub as it was sent; the cache answered {status}: {}",
        String::from_utf8_lossy(&body)
    );
    Ok(())
}

/// #303 AC3: an unspecified address (`0.0.0.0`, `::`) would give every
/// runner a proxy it cannot reach, and git does not fall back from it. The
/// cache refuses it before it creates anything: no handle, no root, no CA.
#[tokio::test]
async fn an_unspecified_listen_address_is_refused_before_anything_is_created() -> Result<()> {
    for listen in ["0.0.0.0:7878", "[::]:7878"] {
        let dir_temp = tempfile::Builder::new()
            .prefix("gridops-git-cache-")
            .tempdir()?;
        let dir = dir_temp.path().to_path_buf();
        let root = dir.join("git-cache");
        let started = git_cache::start(git_cache::Config::new(root.clone(), listen.parse()?)).await;
        let created = root.exists();
        ensure!(
            started.is_err(),
            "the cache started on {listen}, an address no runner can reach"
        );
        ensure!(
            !created,
            "refusing {listen}, the cache still created {}",
            root.display()
        );
    }
    Ok(())
}

/// #311 AC1: `actions/checkout`'s `fetch-depth: 0` fetch, every branch and
/// every tag, through the cache gives what the same fetch straight from
/// GitHub gives: the same refs (annotated tags as tag objects), the same
/// objects, a whole history `git fsck` passes. The next job's identical
/// fetch is answered by the mirror: no upload-pack fetch reaches GitHub.
#[tokio::test]
async fn a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github() -> Result<()>
{
    let Some(run) =
        rerun("a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let full = [
        "--prune",
        "--no-recurse-submodules",
        "origin",
        ALL_BRANCHES,
        ALL_TAGS,
    ];
    let direct = fixture.direct(&full).await?;

    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&first, &full).await?;
    fixture.same_result(&first, &direct).await?;
    let tag = run_git(&fixture.run, &first, &["cat-file", "-t", "refs/tags/v1"]).await?;
    ensure!(
        tag == "tag",
        "v1 reached the checkout as a {tag}, not a tag object"
    );
    // #315: a history fetch is served once the whole mirror is verified.
    fixture.until_served(&full).await?;

    let reached = fixture.github.fetch_calls();
    let second = fixture.client(READER, WIDGETS).await?;
    fixture.checkout_fetch(&second, &full).await?;
    ensure!(
        fixture.github.fetch_calls() == reached,
        "the second job's full fetch reached GitHub ({} upload-pack fetch calls, {reached} before): the mirror did not answer it",
        fixture.github.fetch_calls()
    );
    fixture.same_result(&second, &direct).await?;
    fixture
        .checked_out(&second, &fixture.widgets.bare, &history.head)
        .await
}

/// #311 AC2: `fetch-depth: 2` (`deepen 2`) gives exactly two commits of
/// history, as the same fetch straight from GitHub does, and the next job's
/// identical fetch is answered by the mirror.
#[tokio::test]
async fn a_depth_2_checkout_gets_two_commits_and_its_repeat_never_reaches_github() -> Result<()> {
    let Some(run) =
        rerun("a_depth_2_checkout_gets_two_commits_and_its_repeat_never_reaches_github")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let refspec = format!("+{}:refs/remotes/origin/main", history.head);
    let depth_2 = [
        "--no-tags",
        "--prune",
        "--no-recurse-submodules",
        "--depth=2",
        "origin",
        refspec.as_str(),
    ];
    let direct = fixture.direct(&depth_2).await?;

    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&first, &depth_2).await?;
    fixture.same_result(&first, &direct).await?;
    let count = run_git(
        &fixture.run,
        &first,
        &["rev-list", "--count", "refs/remotes/origin/main"],
    )
    .await?;
    ensure!(count == "2", "a depth-2 fetch gave {count} commits");
    // #315: a history fetch is served once the whole mirror is verified.
    fixture.until_served(&depth_2).await?;

    let reached = fixture.github.fetch_calls();
    let second = fixture.client(READER, WIDGETS).await?;
    fixture.checkout_fetch(&second, &depth_2).await?;
    ensure!(
        fixture.github.fetch_calls() == reached,
        "the second job's depth-2 fetch reached GitHub ({} upload-pack fetch calls, {reached} before): the mirror did not answer it",
        fixture.github.fetch_calls()
    );
    fixture.same_result(&second, &direct).await?;
    fixture
        .checked_out(&second, &fixture.widgets.bare, &history.head)
        .await
}

/// #311 AC3: a job that checked out at depth 1 and then runs checkout's
/// `fetch-depth: 0` fetch in that shallow workspace (`--unshallow`, so
/// `shallow` lines and `deepen 2147483647`) gets the whole history, as a
/// full fetch straight from GitHub does. Once the mirror has it, another
/// job's depth-1 checkout and unshallow are both answered by the mirror.
#[tokio::test]
async fn an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror() -> Result<()> {
    let Some(run) = rerun("an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let refspec = format!("+{}:refs/remotes/origin/main", history.head);
    let depth_1 = [
        "--no-tags",
        "--prune",
        "--no-recurse-submodules",
        "--depth=1",
        "origin",
        refspec.as_str(),
    ];
    let unshallow = [
        "--prune",
        "--no-recurse-submodules",
        "--unshallow",
        "origin",
        ALL_BRANCHES,
        ALL_TAGS,
    ];
    let direct = fixture
        .direct(&[
            "--prune",
            "--no-recurse-submodules",
            "origin",
            ALL_BRANCHES,
            ALL_TAGS,
        ])
        .await?;

    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&first, &depth_1).await?;
    fixture.checkout_fetch(&first, &unshallow).await?;
    fixture.same_result(&first, &direct).await?;
    // #315: a history fetch is served once the whole mirror is verified.
    fixture.until_served(&FULL).await?;

    let reached = fixture.github.fetch_calls();
    let second = fixture.client(READER, WIDGETS).await?;
    fixture.checkout_fetch(&second, &depth_1).await?;
    let after_depth_1 = fixture.github.fetch_calls();
    fixture.checkout_fetch(&second, &unshallow).await?;
    ensure!(
        fixture.github.fetch_calls() == reached,
        "the second job's checkout reached GitHub: {} upload-pack fetch calls for its depth-1 fetch, {} for its unshallow; the mirror did not answer them",
        after_depth_1 - reached,
        fixture.github.fetch_calls() - after_depth_1
    );
    fixture.same_result(&second, &direct).await
}

/// #311 AC4: `fetch-tags: true` (checkout's fetch without `--no-tags`, so
/// `include-tag` and tag following) brings every tag in the fetched
/// history, the annotated `v1` as a tag object and the lightweight `v0`, as
/// the same fetch straight from GitHub does, and the next job's identical
/// fetch is answered by the mirror. At `fetch-depth: 1` (served before
/// #311) only `v1` is in reach; at `fetch-depth: 3` both are. (The
/// `+refs/tags/*` refspec is AC1's fetch.)
#[tokio::test]
async fn fetch_tags_brings_every_tag_in_reach_and_its_repeat_never_reaches_github() -> Result<()> {
    let Some(run) =
        rerun("fetch_tags_brings_every_tag_in_reach_and_its_repeat_never_reaches_github")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let refspec = format!("+{}:refs/remotes/origin/main", history.head);
    for (depth, tags) in [("--depth=1", &["v1"][..]), ("--depth=3", &["v0", "v1"])] {
        let with_tags = [
            "--prune",
            "--no-recurse-submodules",
            depth,
            "origin",
            refspec.as_str(),
        ];
        let direct = fixture.direct(&with_tags).await?;
        let listed = run_git(
            &fixture.run,
            &direct,
            &["for-each-ref", "--format=%(refname:strip=2)", "refs/tags"],
        )
        .await?;
        ensure!(
            listed.lines().eq(tags.iter().copied()),
            "the premise is wrong: {depth} with tags straight from GitHub brings tags {listed:?}, not {tags:?}"
        );

        let first = fixture.client(ADMIN, WIDGETS).await?;
        fixture.checkout_fetch(&first, &with_tags).await?;
        fixture.same_result(&first, &direct).await?;
        let tag = run_git(&fixture.run, &first, &["cat-file", "-t", "refs/tags/v1"]).await?;
        ensure!(
            tag == "tag",
            "v1 reached the {depth} checkout as a {tag}, not a tag object"
        );
        // #315: a history fetch is served once the whole mirror is verified.
        fixture.until_served(&with_tags).await?;

        let reached = fixture.github.fetch_calls();
        let second = fixture.client(READER, WIDGETS).await?;
        fixture.checkout_fetch(&second, &with_tags).await?;
        ensure!(
            fixture.github.fetch_calls() == reached,
            "the second job's {depth} fetch with tags reached GitHub ({} upload-pack fetch calls, {reached} before): the mirror did not answer it",
            fixture.github.fetch_calls()
        );
        fixture.same_result(&second, &direct).await?;
    }
    Ok(())
}

/// #311 AC5: on a `pull_request` event with `fetch-depth: 0`, checkout
/// fetches every branch and tag plus `refs/pull/7/merge` by its commit. The
/// merge commit, which no branch reaches, is fetched into the mirror on that
/// first miss; the next job's identical fetch, and a depth-1 checkout of the
/// merge (the default), are then answered by the mirror.
#[tokio::test]
async fn a_pull_request_merge_commit_is_fetched_into_the_mirror_once_and_then_served() -> Result<()>
{
    let Some(run) =
        rerun("a_pull_request_merge_commit_is_fetched_into_the_mirror_once_and_then_served")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let merge = pull_request(&fixture, &history).await?;
    let merge_refspec = format!("+{merge}:refs/remotes/pull/7/merge");
    let full = [
        "--prune",
        "--no-recurse-submodules",
        "origin",
        ALL_BRANCHES,
        ALL_TAGS,
        merge_refspec.as_str(),
    ];
    let direct = fixture.direct(&full).await?;

    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&first, &full).await?;
    fixture.same_result(&first, &direct).await?;
    run_git(
        &fixture.run,
        &fixture.mirror(WIDGETS),
        &["cat-file", "-e", &format!("{merge}^{{commit}}")],
    )
    .await
    .context("the merge commit of pull request #7 is not in the mirror after a job fetched it")?;
    // #315: a history fetch is served once the whole mirror is verified.
    fixture.until_served(&full).await?;

    let reached = fixture.github.fetch_calls();
    let second = fixture.client(READER, WIDGETS).await?;
    fixture.checkout_fetch(&second, &full).await?;
    ensure!(
        fixture.github.fetch_calls() == reached,
        "the second job's pull request fetch reached GitHub ({} upload-pack fetch calls, {reached} before): the mirror did not answer it",
        fixture.github.fetch_calls()
    );
    fixture.same_result(&second, &direct).await?;
    run_git(
        &fixture.run,
        &second,
        &["checkout", "-q", "--detach", "refs/remotes/pull/7/merge"],
    )
    .await?;
    let head = run_git(&fixture.run, &second, &["rev-parse", "HEAD"]).await?;
    ensure!(head == merge, "checked out {head}, not the merge {merge}");

    let third = fixture.client(READER, WIDGETS).await?;
    fixture
        .checkout_fetch(
            &third,
            &[
                "--no-tags",
                "--prune",
                "--no-recurse-submodules",
                "--depth=1",
                "origin",
                merge_refspec.as_str(),
            ],
        )
        .await?;
    ensure!(
        fixture.github.fetch_calls() == reached,
        "a depth-1 checkout of the merge reached GitHub after the mirror had it"
    );
    let fetched = run_git(
        &fixture.run,
        &third,
        &["rev-parse", "refs/remotes/pull/7/merge"],
    )
    .await?;
    ensure!(
        fetched == merge,
        "the depth-1 checkout fetched {fetched}, not {merge}"
    );
    Ok(())
}

/// #311 AC6: once a mirror holds the full history, a commit pushed after
/// that is fetched into it incrementally: GitHub sends a pack of that
/// commit's new objects only (the commit, its root tree and the one file it
/// changes), not a snapshot of the repository (ten objects here). The
/// depth-1 checkout whose miss causes it leaves the mirror full.
#[tokio::test]
async fn a_commit_pushed_after_the_mirror_went_full_is_fetched_into_it_incrementally() -> Result<()>
{
    let Some(run) =
        rerun("a_commit_pushed_after_the_mirror_went_full_is_fetched_into_it_incrementally")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture
        .checkout_fetch(
            &first,
            &[
                "--prune",
                "--no-recurse-submodules",
                "origin",
                ALL_BRANCHES,
                ALL_TAGS,
            ],
        )
        .await?;
    ensure!(
        !fixture.mirror_is_shallow().await?,
        "after a full checkout the mirror is still shallow"
    );

    let new = commit(&fixture.run, &fixture.widgets, "four").await?;
    let mark = lock(&fixture.github.seen).len();
    let job = fixture.client(READER, WIDGETS).await?;
    fixture.fetched(&job, &new, false).await?;
    fixture
        .checked_out(&job, &fixture.widgets.bare, &new)
        .await?;
    let packs: Vec<u32> = lock(&fixture.github.seen)
        .get(mark..)
        .unwrap_or_default()
        .iter()
        .filter(|seen| seen.path.ends_with("/git-upload-pack"))
        .filter_map(|seen| seen.objects)
        .collect();
    let objects: u32 = packs.iter().sum();
    ensure!(
        (1..=3).contains(&objects),
        "fetching {new} took {objects} object(s) from GitHub (packs {packs:?}); only its commit, root tree and changed file are new"
    );
    ensure!(
        !fixture.mirror_is_shallow().await?,
        "a depth-1 checkout of a new commit made the full mirror shallow again"
    );
    let count = run_git(
        &fixture.run,
        &fixture.mirror(WIDGETS),
        &["rev-list", "--count", &new],
    )
    .await?;
    ensure!(
        count == (history.main.len() + 1).to_string(),
        "the mirror holds {count} commits of {new}'s history, not {}",
        history.main.len() + 1
    );
    Ok(())
}

/// #315 AC1 (a), then AC2: a mirror that looks whole (no `shallow` file)
/// but lacks a parent commit, as an agent restarted over it finds it, is
/// never served from. A job's full fetch gets GitHub's complete answer, the
/// cache warns that verifying it failed, naming the repository and the
/// missing commit, and rebuilds it; a later full fetch is then served from
/// the rebuilt mirror, with no pack from GitHub, and is whole.
#[tokio::test]
async fn a_whole_looking_mirror_missing_a_parent_is_passed_through_and_rebuilt() -> Result<()> {
    let Some(run) = rerun("a_whole_looking_mirror_missing_a_parent_is_passed_through_and_rebuilt")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;

    let mirror = fixture.plant_mirror(&fixture.tips().await?).await?;
    let lost = history.main[1].clone();
    fixture.drop_object(&mirror, &lost).await?;
    ensure!(
        !fixture.mirror_is_shallow().await?,
        "the premise is wrong: the planted mirror is shallow"
    );

    fixture
        .passed_through_then_rebuilt(&captured, &FULL, &direct, Some(&lost))
        .await
}

/// #315 AC1 (b), then AC2: a mirror that holds every object but has a
/// bitmap written while it was shallow (the lossy host's, 2026-12-10) is never served
/// from. The cache has used the mirror (opened it) before the bitmap is
/// written, so the bitmap is not one it deletes on opening; the check fails
/// while a `*.bitmap` is in the mirror (handoff-T-red, from handoff-A
/// finding 11). A job's full fetch gets GitHub's complete answer, the cache
/// warns that verifying the mirror failed, and a later full fetch is served
/// from the rebuilt mirror and is whole.
#[tokio::test]
async fn a_whole_mirror_with_a_bitmap_from_its_shallow_days_is_passed_through_and_rebuilt()
-> Result<()> {
    let Some(run) =
        rerun("a_whole_mirror_with_a_bitmap_from_its_shallow_days_is_passed_through_and_rebuilt")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let merge = pull_request(&fixture, &history).await?;
    // With the merge: the pull request's head, its second parent, is
    // reached through no other want, so a bitmap that leaves it out loses
    // it.
    let merge_refspec = format!("+{merge}:refs/remotes/pull/7/merge");
    let mut full = FULL.to_vec();
    full.push(&merge_refspec);
    let direct = fixture.direct(&full).await?;
    let feature = run_git(
        &fixture.run,
        &fixture.widgets.bare,
        &["rev-parse", "refs/heads/feature"],
    )
    .await?;
    for tip in [&history.head, &feature, &merge] {
        let job = fixture.client(ADMIN, WIDGETS).await?;
        fixture.fetched(&job, tip, false).await?;
    }
    ensure!(
        fixture.mirror_is_shallow().await?,
        "the premise is wrong: depth-1 fetches left a whole mirror"
    );

    // The gc the build before #315 ran while the mirror was shallow, then
    // the unshallow, done outside the cache.
    let mirror = fixture.mirror(WIDGETS);
    run_git(
        &fixture.run,
        &mirror,
        &[
            "-c",
            "repack.writeBitmaps=true",
            "gc",
            "--quiet",
            "--prune=now",
        ],
    )
    .await?;
    let url = format!("file://{}", fixture.widgets.bare.display());
    let refspec = format!("+{0}:refs/gridops/want/{0}", history.head);
    run_git(
        &fixture.run,
        &mirror,
        &[
            "fetch",
            "--quiet",
            "--unshallow",
            "--no-tags",
            &url,
            &refspec,
        ],
    )
    .await?;
    ensure!(
        !fixture.mirror_is_shallow().await? && fixture.stale_bitmap(&mirror).await?,
        "the premise is wrong: the mirror is not whole with a stale bitmap"
    );

    fixture
        .passed_through_then_rebuilt(&captured, &full, &direct, None)
        .await
}

/// #315 AC3: a depth-1 mirror holding several earlier tips (`main`, the
/// branch `feature`, and pull request #7's merge, whose parents are `main`
/// and the pull request's head, also held) is made whole by a history fetch
/// of `feature` only. Every want ref then has its whole history in the
/// mirror, and a full fetch served from it is whole. (Green before #315 as
/// well: git's unshallow deepens every `shallow` line the mirror sends;
/// handoff-T-red records it.)
#[tokio::test]
async fn several_depth_1_tips_made_whole_by_a_history_fetch_of_one_all_get_their_history()
-> Result<()> {
    let Some(run) =
        rerun("several_depth_1_tips_made_whole_by_a_history_fetch_of_one_all_get_their_history")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let merge = pull_request(&fixture, &history).await?;
    let bare = &fixture.widgets.bare;
    let feature = run_git(&fixture.run, bare, &["rev-parse", "refs/heads/feature"]).await?;
    let pull = run_git(&fixture.run, bare, &["rev-parse", "refs/pull/7/head"]).await?;
    let tips = [history.head.clone(), feature.clone(), pull, merge.clone()];
    for tip in &tips {
        let job = fixture.client(ADMIN, WIDGETS).await?;
        fixture.fetched(&job, tip, false).await?;
    }
    ensure!(
        fixture.mirror_is_shallow().await?,
        "the premise is wrong: depth-1 fetches left a whole mirror"
    );

    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &feature, true).await?;
    ensure!(
        !fixture.mirror_is_shallow().await?,
        "a history fetch of {feature} left the mirror shallow"
    );
    let mirror = fixture.mirror(WIDGETS);
    run_git(
        &fixture.run,
        &mirror,
        &[
            "fsck",
            "--connectivity-only",
            "--no-dangling",
            "--no-progress",
        ],
    )
    .await
    .context("the mirror made whole is not connected")?;
    for tip in &tips {
        let held = run_git(&fixture.run, &mirror, &["rev-list", "--count", tip]).await?;
        let upstream = run_git(&fixture.run, bare, &["rev-list", "--count", tip]).await?;
        ensure!(
            held == upstream,
            "the mirror holds {held} commits of {tip}'s history, GitHub {upstream}"
        );
    }

    let merge_refspec = format!("+{merge}:refs/remotes/pull/7/merge");
    let mut full = FULL.to_vec();
    full.push(&merge_refspec);
    let direct = fixture.direct(&full).await?;
    let served = fixture.until_served(&full).await?;
    fixture.same_result(&served, &direct).await
}

/// #385 (in place of #315 AC4): a history fetch that finds its mirror
/// unverified waits for the check, within the request limit, instead of
/// going to GitHub. While the check of the mirror the fetch made whole is
/// held, the fetch gets no answer; once the check is let go, the fetch is
/// served from the mirror, whole, and no fetch was passed through.
#[tokio::test]
async fn a_history_fetch_waits_for_its_mirrors_check_and_is_served_from_the_mirror() -> Result<()> {
    let Some(run) =
        rerun("a_history_fetch_waits_for_its_mirrors_check_and_is_served_from_the_mirror")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &history.head, false).await?;

    fixture.hold_pack_making()?;
    let mark = fixture.calls().len();
    let job = fixture.client(ADMIN, WIDGETS).await?;
    let fetch = fixture.checkout_fetch(&job, &FULL);
    tokio::pin!(fetch);
    let deadline = Instant::now() + SOON;
    while fixture.pack_making_since(mark).is_empty() {
        ensure!(
            Instant::now() < deadline,
            "no check of the mirror the history fetch made whole ran within {SOON:?}"
        );
        tokio::select! {
            done = &mut fetch => {
                done?;
                anyhow::bail!("the history fetch was answered before its mirror's check ran");
            }
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
    ensure!(
        tokio::time::timeout(Duration::from_secs(2), &mut fetch)
            .await
            .is_err(),
        "the history fetch was answered while its mirror's check was held: it went to GitHub rather than wait for the check"
    );
    fixture.release_pack_making()?;
    tokio::time::timeout(SOON, &mut fetch)
        .await
        .context(format!(
            "the history fetch got no answer within {SOON:?} of its mirror's check being let go"
        ))??;
    fixture.same_result(&job, &direct).await?;
    let passed = captured.logged(|line| line.contains("passed a fetch"));
    ensure!(
        passed.is_empty(),
        "a fetch was passed to GitHub while it could wait for the check: {passed:?}"
    );
    ensure!(
        !captured
            .logged(|line| line.contains("served a full"))
            .is_empty(),
        "the history fetch was not served from the mirror"
    );
    Ok(())
}

/// #385: a fetch waits for its mirror's check no longer than the request
/// limit. Past it, the fetch goes to GitHub, with a warning naming the
/// check, and gets GitHub's whole answer; the check carries on, and once it
/// passes the next history fetch is served from the mirror.
#[tokio::test]
async fn a_history_fetch_waits_for_the_check_no_longer_than_the_request_limit() -> Result<()> {
    let Some(run) = rerun("a_history_fetch_waits_for_the_check_no_longer_than_the_request_limit")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        config.with_request_refresh_limit(Duration::from_secs(3))
    })
    .await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &history.head, false).await?;

    fixture.hold_pack_making()?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    tokio::time::timeout(SOON, fixture.checkout_fetch(&job, &FULL))
        .await
        .context(format!(
            "the history fetch got no answer within {SOON:?} while its mirror's check was held: it waited past the 3s request limit"
        ))??;
    fixture.same_result(&job, &direct).await?;
    captured
        .warning(
            "the warning of a fetch that waited the limit for the check",
            |line| line.contains("request limit for the check of its mirror's history"),
        )
        .await?;
    fixture.release_pack_making()?;
    let served = fixture.until_served(&FULL).await?;
    fixture.same_result(&served, &direct).await
}

/// #385: after a restart, a mirror unchanged since its last passing check
/// is served at once. The new cache's first history fetch of it is answered
/// from the mirror, with no check run and nothing passed through.
#[tokio::test]
async fn after_a_restart_a_mirror_unchanged_since_its_check_is_served_at_once() -> Result<()> {
    let Some(run) = rerun("after_a_restart_a_mirror_unchanged_since_its_check_is_served_at_once")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let mut fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &history.head, false).await?;
    fixture.until_served(&FULL).await?;
    fixture.until_verified_recorded().await?;

    fixture.restart().await?;
    let before = captured.lines().len();
    let reached = fixture.github.fetch_calls();
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&job, &FULL).await?;
    fixture.same_result(&job, &direct).await?;
    ensure!(
        fixture.github.fetch_calls() == reached,
        "the first history fetch after the restart reached GitHub"
    );
    let since = captured.lines().split_off(before);
    ensure!(
        since.contains("is unchanged since its last check"),
        "the restarted cache did not take the mirror's record of its check:\n{since}"
    );
    ensure!(
        !since.contains("verified the history"),
        "the restarted cache checked the unchanged mirror again before serving it:\n{since}"
    );
    Ok(())
}

/// #385: a mirror changed since its last check is not trusted after a
/// restart: with a ref added to it outside the cache, its record no longer
/// matches, so the new cache checks it before serving its history.
#[tokio::test]
async fn after_a_restart_a_mirror_with_a_new_ref_is_checked_again() -> Result<()> {
    let Some(run) = rerun("after_a_restart_a_mirror_with_a_new_ref_is_checked_again")? else {
        return Ok(());
    };
    changed_then_restarted(run, "a ref added", |fixture, history| {
        let first = history.main[0].clone();
        let mirror = fixture.mirror(WIDGETS);
        Box::pin(async move {
            run_git(
                &fixture.run,
                &mirror,
                &["update-ref", &format!("refs/gridops/want/{first}"), &first],
            )
            .await
            .map(drop)
        })
    })
    .await
}

/// #385: as above, the change a loose object written into the mirror,
/// which touches no ref and no pack.
#[tokio::test]
async fn after_a_restart_a_mirror_with_a_new_loose_object_is_checked_again() -> Result<()> {
    let Some(run) = rerun("after_a_restart_a_mirror_with_a_new_loose_object_is_checked_again")?
    else {
        return Ok(());
    };
    changed_then_restarted(run, "a loose object written", |fixture, _| {
        let mirror = fixture.mirror(WIDGETS);
        let file = fixture.run.dir.join("loose.txt");
        Box::pin(async move {
            fs::write(&file, "a loose object no ref names\n")?;
            let file = file.to_string_lossy().into_owned();
            run_git(&fixture.run, &mirror, &["hash-object", "-w", &file])
                .await
                .map(drop)
        })
    })
    .await
}

/// #385: a mirror whose packs were replaced since its last check is not
/// trusted after a restart, though its refs and loose objects are the same.
/// Its loose objects are packed first and its check recorded again (one
/// restart); then it is repacked with other deltas, which gives the same
/// objects a pack of another name (git names a pack by its content), and
/// the agent restarts again: the new cache checks the mirror before serving
/// its history.
#[tokio::test]
async fn after_a_restart_a_repacked_mirror_is_checked_again() -> Result<()> {
    let Some(run) = rerun("after_a_restart_a_repacked_mirror_is_checked_again")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let mut fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &history.head, false).await?;
    fixture.until_served(&FULL).await?;
    fixture.until_verified_recorded().await?;
    let mirror = fixture.mirror(WIDGETS);
    let marker = mirror.join("gridops-verified");

    // Every object packed, then the check recorded again with no loose
    // object left.
    run_git(&fixture.run, &mirror, &["repack", "-a", "-d", "-q"]).await?;
    let first = fs::read_to_string(&marker)?;
    fixture.restart().await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&job, &FULL).await?;
    let deadline = Instant::now() + SOON;
    while fs::read_to_string(&marker).unwrap_or_default() == first {
        ensure!(
            Instant::now() < deadline,
            "the mirror's check was not recorded again within {SOON:?} of the restart after its loose objects were packed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let packs = |mirror: &Path| -> Result<Vec<String>> {
        let mut names: Vec<String> = fs::read_dir(mirror.join("objects").join("pack"))?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_>>()?;
        names.sort();
        Ok(names)
    };
    let before = packs(&mirror)?;

    run_git(
        &fixture.run,
        &mirror,
        &["repack", "-a", "-d", "-f", "-q", "--window=0"],
    )
    .await?;
    ensure!(
        packs(&mirror)? != before,
        "the premise is wrong: repacking with other deltas kept the pack's name: {before:?}"
    );
    fixture.restart().await?;
    let since_restart = captured.lines().len();
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&job, &FULL).await?;
    fixture.same_result(&job, &direct).await?;
    let since = captured.lines().split_off(since_restart);
    ensure!(
        !since.contains("is unchanged since its last check"),
        "after a repack, the restarted cache trusted the mirror's record of its check:\n{since}"
    );
    ensure!(
        since.contains("verified the history"),
        "after a repack, the restarted cache served the mirror's history without checking it:\n{since}"
    );
    Ok(())
}

/// The mirror of `acme/widgets` made whole and its check recorded; then
/// `change` made to it outside the cache (`what`) and the agent restarted.
/// The new cache must not take the record: it checks the mirror before it
/// serves its history, and the job still gets the whole answer.
async fn changed_then_restarted(
    run: Run,
    what: &str,
    change: impl for<'a> FnOnce(
        &'a Fixture,
        &'a History,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + 'a>>,
) -> Result<()> {
    let captured = Captured::start()?;
    let mut fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &history.head, false).await?;
    fixture.until_served(&FULL).await?;
    fixture.until_verified_recorded().await?;

    change(&fixture, &history).await?;
    fixture.restart().await?;
    let before = captured.lines().len();
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&job, &FULL).await?;
    fixture.same_result(&job, &direct).await?;
    let since = captured.lines().split_off(before);
    ensure!(
        !since.contains("is unchanged since its last check"),
        "after {what}, the restarted cache trusted the mirror's record of its check:\n{since}"
    );
    ensure!(
        since.contains("verified the history"),
        "after {what}, the restarted cache served the mirror's history without checking it:\n{since}"
    );
    Ok(())
}

/// #385: a warm-up that fetches a new commit into a whole mirror checks it
/// at once, with no job asking, so the next job's history fetch finds it
/// verified.
#[tokio::test]
async fn a_warm_up_that_fetches_into_a_whole_mirror_checks_it_at_once() -> Result<()> {
    let Some(run) = rerun("a_warm_up_that_fetches_into_a_whole_mirror_checks_it_at_once")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| config.with_warm_interval(WARM)).await?;
    fixture.github.publish(WIDGETS);
    fixture.until_served(&FULL).await?;

    let new = commit(&fixture.run, &fixture.widgets, "two").await?;
    fixture
        .until_mirror_has(
            &new,
            SOON,
            "no warm-up fetched main's new head into the whole mirror a job used",
        )
        .await?;
    let deadline = Instant::now() + SOON;
    loop {
        let lines = captured.lines();
        let warmed = lines.rfind("for a warm-up");
        if warmed.is_some_and(|at| lines[at..].contains("verified the history")) {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "no check of the whole mirror followed the warm-up that fetched {new} into it within {SOON:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

/// #315 AC6, the trigger: a depth-1 mirror of several tips is gc'd while it
/// is shallow, with maintenance's own command and the mirror's own config,
/// then made whole by a history fetch. A full fetch through the cache is
/// whole, both the one that made it whole and the next one served from it.
/// (Before #315 the gc wrote a bitmap and the fetch failed with "did not
/// send all necessary objects".)
#[tokio::test]
async fn a_mirror_gcd_while_shallow_then_made_whole_serves_a_whole_full_fetch() -> Result<()> {
    let Some(run) = rerun("a_mirror_gcd_while_shallow_then_made_whole_serves_a_whole_full_fetch")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let merge = pull_request(&fixture, &history).await?;
    let feature = run_git(
        &fixture.run,
        &fixture.widgets.bare,
        &["rev-parse", "refs/heads/feature"],
    )
    .await?;
    for tip in [&history.head, &feature, &merge] {
        let job = fixture.client(ADMIN, WIDGETS).await?;
        fixture.fetched(&job, tip, false).await?;
    }
    ensure!(
        fixture.mirror_is_shallow().await?,
        "the premise is wrong: depth-1 fetches left a whole mirror"
    );
    // maintenance::tidy's gc.
    run_git(
        &fixture.run,
        &fixture.mirror(WIDGETS),
        &["gc", "--quiet", "--prune=now"],
    )
    .await?;

    let merge_refspec = format!("+{merge}:refs/remotes/pull/7/merge");
    let mut full = FULL.to_vec();
    full.push(&merge_refspec);
    let direct = fixture.direct(&full).await?;
    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&first, &full).await?;
    fixture.same_result(&first, &direct).await?;
    ensure!(
        !fixture.mirror_is_shallow().await?,
        "the full fetch did not make the mirror whole"
    );
    let served = fixture.until_served(&full).await?;
    fixture.same_result(&served, &direct).await
}

/// #315 AC6, config: every mirror is configured to write no bitmap
/// (`repack.writeBitmaps=false`): one the cache creates (`acme/secret`'s),
/// and one the build before #315 created, once the cache has opened it.
#[tokio::test]
async fn every_mirror_new_or_existing_is_configured_to_write_no_bitmap() -> Result<()> {
    let Some(run) = rerun("every_mirror_new_or_existing_is_configured_to_write_no_bitmap")? else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let new = fixture.client(ADMIN, SECRET).await?;
    fixture.fetched(&new, &fixture.secret, false).await?;
    let sha = fixture.commits[1].clone();
    let existing = fixture.plant_mirror(std::slice::from_ref(&sha)).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &sha, false).await?;

    for (which, mirror) in [
        ("the mirror the cache created", fixture.mirror(SECRET)),
        ("the mirror an earlier build created", existing),
    ] {
        let deadline = Instant::now() + SOON;
        loop {
            let set = fixture.config_bool(&mirror, "repack.writeBitmaps").await?;
            if set.as_deref() == Some("false") {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "{which} has repack.writeBitmaps {set:?}, not false, {SOON:?} after the cache used it"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    Ok(())
}

/// #315 AC6, the one-time delete: a mirror an earlier build created and
/// gc'd holds a pack's bitmap and a multi-pack-index's; once the cache has
/// opened it (a job's depth-1 fetch), neither is left.
#[tokio::test]
async fn the_bitmaps_an_existing_mirror_holds_are_deleted_when_the_cache_opens_it() -> Result<()> {
    let Some(run) =
        rerun("the_bitmaps_an_existing_mirror_holds_are_deleted_when_the_cache_opens_it")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let sha = fixture.commits[1].clone();
    let mirror = fixture.plant_mirror(std::slice::from_ref(&sha)).await?;
    run_git(&fixture.run, &mirror, &["gc", "--quiet", "--prune=now"]).await?;
    run_git(
        &fixture.run,
        &mirror,
        &["multi-pack-index", "write", "--bitmap"],
    )
    .await?;
    let planted = Fixture::bitmaps(&mirror)?;
    ensure!(
        planted.len() == 2,
        "the premise is wrong: the planted mirror holds bitmaps {planted:?}, not a pack's and a multi-pack-index's"
    );

    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &sha, false).await?;
    fixture
        .checked_out(&job, &fixture.widgets.bare, &sha)
        .await?;
    let deadline = Instant::now() + SOON;
    loop {
        let left = Fixture::bitmaps(&mirror)?;
        if left.is_empty() {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "{SOON:?} after the cache opened the mirror it still holds {left:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// #315 AC6, serving: `upload-pack` never uses a bitmap. A whole, verified
/// mirror that a stale bitmap appears in afterwards (a pack's, then a
/// multi-pack-index's) still serves a full fetch from the mirror, and it is
/// whole.
#[tokio::test]
async fn a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve() -> Result<()> {
    let Some(run) = rerun("a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve")? else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&job, &FULL).await?;
    fixture.until_served(&FULL).await?;

    let mirror = fixture.mirror(WIDGETS);
    // The mirror's own `pack.useBitmaps=false` is a second layer; with it
    // gone only the setting the serving upload-pack runs with keeps the
    // bitmap unread, which is what this test pins.
    run_git(
        &fixture.run,
        &mirror,
        &["config", "--unset-all", "pack.useBitmaps"],
    )
    .await?;
    for kind in [Bitmap::Pack, Bitmap::MultiPackIndex] {
        fixture.plant_stale_bitmap(&mirror, kind).await?;
        let reached = fixture.github.fetch_calls();
        let job = fixture.client(ADMIN, WIDGETS).await?;
        fixture.checkout_fetch(&job, &FULL).await.context(format!(
            "a full fetch served with a stale {kind:?} bitmap in the mirror"
        ))?;
        ensure!(
            fixture.github.fetch_calls() == reached,
            "with a stale {kind:?} bitmap in the verified mirror the full fetch went to GitHub: the mirror did not serve it"
        );
        fixture.same_result(&job, &direct).await?;
    }
    Ok(())
}

/// #315 design item 4: when `upload-pack` on a whole mirror fails after it
/// has started sending (here a verified mirror loses a commit), the cache
/// logs it at warning level with the repository.
#[tokio::test]
async fn upload_pack_failing_after_it_started_sending_is_a_warning_naming_the_repository()
-> Result<()> {
    let Some(run) =
        rerun("upload_pack_failing_after_it_started_sending_is_a_warning_naming_the_repository")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.checkout_fetch(&job, &FULL).await?;
    fixture.until_served(&FULL).await?;

    let mirror = fixture.mirror(WIDGETS);
    fixture.drop_object(&mirror, &history.main[1]).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    let mut args = vec!["-c", "protocol.version=2", "fetch"];
    args.extend(FULL);
    // The job's fetch fails: the mirror answered it, then upload-pack died.
    output(fixture.runner_git(&job, &args)).await?;
    captured
        .warning(
            "that upload-pack on acme/widgets' mirror failed after it started sending",
            |line| line.contains(&format!("{OWNER}/{WIDGETS}")) && line.contains("upload-pack"),
        )
        .await?;
    Ok(())
}

/// #323 AC1 (design item 1), and item 6: with GitHub's side of the cache's
/// refresh held, a job's fetch through the cache is answered within the
/// request-path limit plus a margin, with what a fetch straight from GitHub
/// gets, and the cache logs that the refresh hit the limit, naming the
/// repository. The refresh is not cancelled: released, it completes in the
/// background, and the next job's fetch is served from the mirror with no
/// second refresh.
#[tokio::test]
async fn a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background()
-> Result<()> {
    let Some(run) = rerun(
        "a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background",
    )?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| config.with_request_refresh_limit(LIMIT)).await?;
    let sha = fixture.commits[1].clone();
    fixture.github.stall(&sha, &[Treatment::Hold]);

    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture
        .fetched_within(&job, &sha, LIMIT + MARGIN)
        .await
        .context(format!(
            "with GitHub's side of the refresh held, the job waited past the {LIMIT:?} limit"
        ))?;
    ensure!(
        fixture.github.stalled() == 1,
        "the cache's refresh of {sha} never reached GitHub, so nothing was held"
    );
    // `same_result` first: `checked_out` creates `main` in the job's
    // repository, which the direct fetch never has.
    let direct = fixture.direct_depth_1(&sha).await?;
    fixture.same_result(&job, &direct).await?;
    fixture
        .checked_out(&job, &fixture.widgets.bare, &sha)
        .await?;
    let hit = captured.logged(|line| {
        line.contains(&format!("{OWNER}/{WIDGETS}")) && line.to_lowercase().contains("limit")
    });
    ensure!(
        !hit.is_empty(),
        "no info or warning line names {OWNER}/{WIDGETS} and the limit its refresh hit; the log:\n{}",
        captured.lines()
    );

    fixture.github.release();
    fixture
        .until_mirror_has(
            &sha,
            SOON,
            "the held refresh, released, did not complete in the background: the mirror never got the commit",
        )
        .await?;
    let reached = fixture.github.fetches(&sha);
    let next = fixture.client(READER, WIDGETS).await?;
    fixture.fetched(&next, &sha, false).await?;
    fixture
        .checked_out(&next, &fixture.widgets.bare, &sha)
        .await?;
    ensure!(
        fixture.github.fetches(&sha) == reached,
        "the next fetch of {sha}, after the background refresh, reached GitHub: the mirror did not serve it"
    );
    let refreshes = fixture.refreshes(&sha);
    ensure!(
        refreshes.len() == 1,
        "expected the one refresh of {sha}, carried on in the background; got {refreshes:?}"
    );
    Ok(())
}

/// #323 AC2 (design item 2): two jobs fetch the same missing commit while its
/// refresh is held at GitHub, the second once the first's refresh is under
/// way. Each is answered within the limit plus a margin of its own start,
/// with GitHub's result, and only one refresh ran: the second waited on the
/// first's for no longer than the limit and started none of its own.
#[tokio::test]
async fn two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit() -> Result<()>
{
    let Some(run) =
        rerun("two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit")?
    else {
        return Ok(());
    };
    let fixture =
        Arc::new(fixture_with(run, |config| config.with_request_refresh_limit(LIMIT)).await?);
    let sha = fixture.commits[1].clone();
    fixture.github.stall(&sha, &[Treatment::Hold]);
    let (first, second) = (
        fixture.client(ADMIN, WIDGETS).await?,
        fixture.client(READER, WIDGETS).await?,
    );
    let job = |dir: PathBuf| {
        let (fixture, sha) = (Arc::clone(&fixture), sha.clone());
        tokio::spawn(async move {
            fixture.fetched_within(&dir, &sha, LIMIT + MARGIN).await?;
            Ok::<_, anyhow::Error>(dir)
        })
    };
    let first = job(first);
    fixture
        .github
        .until_stalled(1, "the first job's refresh never reached GitHub")
        .await?;
    let second = job(second);
    let direct = fixture.direct_depth_1(&sha).await?;
    for (which, job) in [("first", first), ("second", second)] {
        let dir = job.await?.context(format!(
            "the {which} of two jobs waiting on one held refresh"
        ))?;
        // `same_result` first: `checked_out` creates `main` in the job's
        // repository, which the direct fetch never has.
        fixture.same_result(&dir, &direct).await?;
        fixture
            .checked_out(&dir, &fixture.widgets.bare, &sha)
            .await?;
    }
    ensure!(
        fixture.github.stalled() == 1,
        "{} refreshes of {sha} reached GitHub for two jobs: the second started its own",
        fixture.github.stalled()
    );

    fixture.github.release();
    fixture
        .until_mirror_has(
            &sha,
            SOON,
            "the held refresh, released, did not complete in the background",
        )
        .await?;
    let refreshes = fixture.refreshes(&sha);
    ensure!(
        refreshes.len() == 1,
        "two jobs caused {} refreshes: {refreshes:?}",
        refreshes.len()
    );
    Ok(())
}

/// #323 AC3: a refresh that fails (GitHub resets the connection in the
/// middle of its answer) answers at once, not after the limit (here 30 s),
/// both the job that started it and a job waiting on it. The waiting job
/// starts no refresh of its own after the failure: GitHub holds any later
/// one, so a job that started one would not be answered at once.
#[tokio::test]
async fn a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_not_after_the_limit()
-> Result<()> {
    let Some(run) =
        rerun("a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_not_after_the_limit")?
    else {
        return Ok(());
    };
    // #385: no attempt after the first, so the refresh fails when its one
    // fetch is cut short.
    let fixture = Arc::new(
        fixture_with(run, |config| {
            config
                .with_request_refresh_limit(LONG_LIMIT)
                .with_retry_waits(Vec::new())
        })
        .await?,
    );
    let sha = fixture.commits[1].clone();
    fixture
        .github
        .stall(&sha, &[Treatment::HoldThenReset, Treatment::Hold]);
    let (first, second) = (
        fixture.client(ADMIN, WIDGETS).await?,
        fixture.client(READER, WIDGETS).await?,
    );
    let job = |dir: PathBuf| {
        let (fixture, sha) = (Arc::clone(&fixture), sha.clone());
        tokio::spawn(async move {
            let answered = fixture.fetched_within(&dir, &sha, STEP).await?;
            fixture
                .checked_out(&dir, &fixture.widgets.bare, &sha)
                .await?;
            Ok::<_, anyhow::Error>(answered)
        })
    };
    let first = job(first);
    fixture
        .github
        .until_stalled(1, "the first job's refresh never reached GitHub")
        .await?;
    // The second job is waiting on that refresh once its own `git` has
    // listed the refs through the cache and sent its fetch.
    let listed = fixture.github.job_requests("/info/refs");
    let second = job(second);
    let deadline = Instant::now() + SOON;
    while fixture.github.job_requests("/info/refs") <= listed {
        ensure!(
            Instant::now() < deadline,
            "the second job's git never reached GitHub through the cache"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;

    let failed = Instant::now();
    fixture.github.release();
    for (which, job) in [("first", first), ("second", second)] {
        let answered = tokio::time::timeout_at((failed + AT_ONCE).into(), job)
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "the {which} job got no answer within {AT_ONCE:?} of its refresh failing (the limit is {LONG_LIMIT:?})"
                )
            })??
            .context(format!("the {which} job"))?;
        ensure!(
            answered.duration_since(failed) < AT_ONCE,
            "the {which} job was answered {:?} after the refresh failed",
            answered.duration_since(failed)
        );
    }
    Ok(())
}

/// #323 AC4, first bullet: a mirror a job used recently is refreshed on the
/// warm-up timer. `acme/widgets` reads with no credential here, as a public
/// repository: the warm-up has none (#323 handoff-A finding 10). A commit
/// pushed to `main` afterwards reaches the mirror with no job asking for it,
/// and a job's fetch of it is then served from the mirror.
#[tokio::test]
async fn a_mirror_a_job_used_recently_is_refreshed_on_the_warm_up_timer() -> Result<()> {
    let Some(run) = rerun("a_mirror_a_job_used_recently_is_refreshed_on_the_warm_up_timer")? else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| config.with_warm_interval(WARM)).await?;
    fixture.github.publish(WIDGETS);
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;

    let new = commit(&fixture.run, &fixture.widgets, "two").await?;
    fixture
        .until_mirror_has(
            &new,
            SOON,
            "no warm-up fetched main's new head into the mirror a job used",
        )
        .await?;
    let reached = fixture.github.fetches(&new);
    let next = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&next, &new, false).await?;
    fixture
        .checked_out(&next, &fixture.widgets.bare, &new)
        .await?;
    ensure!(
        fixture.github.fetches(&new) == reached,
        "a job's fetch of the warmed commit {new} reached GitHub"
    );
    Ok(())
}

/// #323 AC4, second bullet: a mirror no job used within the window is not
/// refreshed. While the job's use is within the (3 s) window, the warm-up
/// reaches GitHub for the mirror; from a little past it, the cache sends
/// GitHub nothing for it, and a commit pushed then does not reach the
/// mirror. A warm-up does not count as a use.
#[tokio::test]
async fn a_mirror_no_job_used_within_the_window_is_not_refreshed() -> Result<()> {
    let Some(run) = rerun("a_mirror_no_job_used_within_the_window_is_not_refreshed")? else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| {
        config.with_warm_interval(WARM).with_warm_window(WINDOW)
    })
    .await?;
    fixture.github.publish(WIDGETS);
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;
    let used = Instant::now();
    let mark = lock(&fixture.github.seen).len();

    let premise = used + WINDOW;
    while fixture.github.cache_requests(mark).is_empty() {
        ensure!(
            Instant::now() < premise,
            "no warm-up of the mirror reached GitHub within the {WINDOW:?} window after a job used it"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Past the window, with time for a warm-up already under way to end.
    let quiet = used + WINDOW + WARM * 2 + Duration::from_secs(1);
    tokio::time::sleep_until(quiet.into()).await;
    let mark = lock(&fixture.github.seen).len();
    let new = commit(&fixture.run, &fixture.widgets, "two").await?;
    tokio::time::sleep(WARM * 10).await;
    let late = fixture.github.cache_requests(mark);
    ensure!(
        late.is_empty(),
        "the cache sent GitHub {} request(s) for the mirror between {:?} and {:?} after the job's last use, past the {WINDOW:?} window",
        late.len(),
        quiet.duration_since(used),
        Instant::now().duration_since(used)
    );
    ensure!(
        !fixture.mirror_has(&new).await?,
        "a commit pushed past the window reached the mirror no job used within it"
    );
    Ok(())
}

/// #323 AC4, third bullet: a warm-up that fails backs off, and a success
/// resets the backoff. While the cache's own requests are cut short, the gaps
/// between its warm-ups of the mirror grow: the one after the third failure
/// in a row is at least three warm intervals (with no backoff it is at most
/// two, jitter included). Once GitHub answers again, a warm-up succeeds (the
/// commit pushed meanwhile reaches the mirror); and the next warm-up after it
/// comes within the interval again, not after the backed-off wait.
#[tokio::test]
async fn warm_up_failures_back_off_and_a_success_resets_the_backoff() -> Result<()> {
    let Some(run) = rerun("warm_up_failures_back_off_and_a_success_resets_the_backoff")? else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| config.with_warm_interval(WARM)).await?;
    fixture.github.publish(WIDGETS);
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;

    let mark = lock(&fixture.github.seen).len();
    fixture.github.outage(true);
    let deadline = Instant::now() + Duration::from_secs(30);
    let failed = loop {
        let failed = runs(
            &fixture
                .github
                .cache_requests(mark)
                .into_iter()
                .filter(|(_, reset)| *reset)
                .map(|(at, _)| at)
                .collect::<Vec<_>>(),
        );
        if failed.len() >= 4 {
            break failed;
        }
        ensure!(
            Instant::now() < deadline,
            "{} failed warm-up(s) of the mirror in 30s while GitHub cut short its answers to the cache; expected 4",
            failed.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let gaps: Vec<Duration> = failed
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]))
        .collect();
    ensure!(
        gaps[2] >= WARM * 3,
        "the warm-up after the third failure in a row came {:?} after it, the gaps {gaps:?} for a {WARM:?} interval: no backoff",
        gaps[2]
    );

    let new = commit(&fixture.run, &fixture.widgets, "two").await?;
    fixture.github.outage(false);
    fixture
        .until_mirror_has(
            &new,
            Duration::from_secs(40),
            "no warm-up succeeded once GitHub answered again",
        )
        .await?;
    let succeeded = Instant::now();
    let mark = lock(&fixture.github.seen).len();
    fixture.github.outage(true);
    let next = succeeded + WARM * 6;
    while fixture.github.cache_requests(mark).is_empty() {
        ensure!(
            Instant::now() < next,
            "no warm-up came within {:?} of a successful one, for a {WARM:?} interval: the success did not reset the backoff",
            WARM * 6
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// #323 AC4, last bullet: no request waits on a warm-up past the limit. A
/// warm-up's fetch of main's new head is held at GitHub; a job's fetch of
/// that commit is answered within the limit plus a margin, with GitHub's
/// result.
#[tokio::test]
async fn a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up() -> Result<()> {
    let Some(run) = rerun("a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up")? else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| {
        config
            .with_request_refresh_limit(LIMIT)
            .with_warm_interval(WARM)
    })
    .await?;
    fixture.github.publish(WIDGETS);
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;

    let new_head = {
        // The stall is in place before the commit exists, so no warm-up
        // fetches it unheld.
        let work = &fixture.widgets.work;
        fs::write(work.join("notes.txt"), "two\n")?;
        run_git(&fixture.run, work, &["add", "-A"]).await?;
        run_git(&fixture.run, work, &["commit", "-q", "-m", "two"]).await?;
        run_git(&fixture.run, work, &["rev-parse", "HEAD"]).await?
    };
    fixture.github.stall(&new_head, &[Treatment::Hold]);
    let bare = fixture.widgets.bare.to_string_lossy().into_owned();
    run_git(
        &fixture.run,
        &fixture.widgets.work,
        &["push", "-q", &bare, "HEAD:refs/heads/main"],
    )
    .await?;
    fixture
        .github
        .until_stalled(1, "no warm-up asked GitHub for main's new head")
        .await?;

    let next = fixture.client(ADMIN, WIDGETS).await?;
    fixture
        .fetched_within(&next, &new_head, LIMIT + MARGIN)
        .await
        .context(format!(
            "with a warm-up's fetch of the commit held at GitHub, the job waited past the {LIMIT:?} limit"
        ))?;
    // `same_result` first: `checked_out` creates `main` in the job's
    // repository, which the direct fetch never has.
    let direct = fixture.direct_depth_1(&new_head).await?;
    fixture.same_result(&next, &direct).await?;
    fixture
        .checked_out(&next, &fixture.widgets.bare, &new_head)
        .await
}

/// #323 design item 4 (handoff-A finding 10): the warm-up has no credential,
/// so a repository GitHub does not serve without one is skipped once GitHub
/// refuses it: the cache stops asking GitHub about it (no backoff, no retry)
/// and logs it once, naming the repository.
#[tokio::test]
async fn a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once() -> Result<()> {
    let Some(run) = rerun("a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| config.with_warm_interval(WARM)).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;
    let mark = lock(&fixture.github.seen).len();

    let deadline = Instant::now() + SOON;
    let first = loop {
        if let Some((at, _)) = fixture.github.cache_requests(mark).first() {
            break *at;
        }
        ensure!(
            Instant::now() < deadline,
            "no warm-up of the mirror a job used reached GitHub within {SOON:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    tokio::time::sleep(WARM * 10).await;
    let later: Vec<Duration> = fixture
        .github
        .cache_requests(mark)
        .into_iter()
        .map(|(at, _)| at.duration_since(first))
        .filter(|after| *after > Duration::from_secs(1))
        .collect();
    ensure!(
        later.is_empty(),
        "the warm-up kept asking GitHub about a repository it refused: requests {later:?} after the first"
    );
    let logged = captured.logged(|line| {
        line.contains(&format!("{OWNER}/{WIDGETS}")) && line.to_lowercase().contains("warm")
    });
    ensure!(
        logged.len() == 1,
        "expected one info or warning line about warming {OWNER}/{WIDGETS}, got {}: {logged:?}",
        logged.len()
    );
    Ok(())
}

/// The instants of `requests` that start a warm-up run: a request that comes
/// within [`ONE_RUN`] of the one before is part of the same run.
fn runs(requests: &[Instant]) -> Vec<Instant> {
    let mut runs: Vec<Instant> = Vec::new();
    let mut last: Option<Instant> = None;
    for &at in requests {
        if last.is_none_or(|last| at.duration_since(last) > ONE_RUN) {
            runs.push(at);
        }
        last = Some(at);
    }
    runs
}

/// #323 AC5: the request-path limit, the warm-up interval and its window
/// default to 60 s, 3 min and 1 h, and each setting is a whole number of
/// seconds: unset or blank is the default, as is anything else that is not
/// a whole number (which never stops the agent).
#[test]
fn the_refresh_limit_and_warm_up_settings_are_whole_seconds_with_defaults() -> Result<()> {
    ensure!(
        git_cache::DEFAULT_REQUEST_REFRESH_LIMIT == Duration::from_secs(60),
        "the default request refresh limit is {:?}",
        git_cache::DEFAULT_REQUEST_REFRESH_LIMIT
    );
    ensure!(
        git_cache::DEFAULT_WARM_INTERVAL == Duration::from_mins(3),
        "the default warm interval is {:?}",
        git_cache::DEFAULT_WARM_INTERVAL
    );
    ensure!(
        git_cache::DEFAULT_WARM_WINDOW == Duration::from_hours(1),
        "the default warm window is {:?}",
        git_cache::DEFAULT_WARM_WINDOW
    );
    let default = Duration::from_secs(7);
    for (value, expected) in [
        (None, default),
        (Some(""), default),
        (Some("  "), default),
        (Some("90"), Duration::from_secs(90)),
        (Some(" 90\n"), Duration::from_secs(90)),
        (Some("0"), Duration::ZERO),
        (Some("1.5"), default),
        (Some("-1"), default),
        (Some("90s"), default),
        (Some("ninety"), default),
    ] {
        let got = git_cache::seconds_setting("GRIDOPS_AGENT_GIT_CACHE_TEST_SECS", value, default);
        ensure!(
            got == expected,
            "the setting {value:?} gives {got:?}, not {expected:?}"
        );
    }
    Ok(())
}

/// #323 AC5: `docs/fleet-agent.md`'s settings table has a row for each new
/// setting, with its default in seconds.
#[test]
fn the_refresh_limit_and_warm_up_settings_are_documented_with_their_defaults() -> Result<()> {
    const DOC: &str = include_str!("../../../docs/fleet-agent.md");
    for (name, default) in [
        ("GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS", "60"),
        ("GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS", "180"),
        ("GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS", "3600"),
    ] {
        let row = DOC
            .lines()
            .find(|line| line.starts_with(&format!("| `{name}` |")));
        ensure!(
            row.is_some_and(|row| {
                row.contains(&format!("default {default}"))
                    || row.contains(&format!("default `{default}`"))
            }),
            "docs/fleet-agent.md's settings table has no row for {name} with \"default {default}\": {row:?}"
        );
    }
    Ok(())
}

/// #323 AC6 (design item 3), the part that holds whatever the measurement
/// finds: a refresh asks GitHub, over protocol v2, for the commit the job
/// wants and nothing else: no ref listing, no tag sweep, no refspec but the
/// want ref's. A guard: on the code before #323 this already holds.
#[tokio::test]
async fn a_refresh_asks_github_over_protocol_v2_for_the_wanted_commit_only() -> Result<()> {
    let Some(run) = rerun("a_refresh_asks_github_over_protocol_v2_for_the_wanted_commit_only")?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let sha = fixture.commits[1].clone();
    let mark = lock(&fixture.github.seen).len();
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &sha, false).await?;

    let bodies: Vec<Vec<u8>> = lock(&fixture.github.seen)
        .get(mark..)
        .unwrap_or_default()
        .iter()
        .filter(|seen| !seen.job && seen.path.ends_with("/git-upload-pack"))
        .map(|seen| seen.body.clone())
        .collect();
    ensure!(
        !bodies.is_empty(),
        "the refresh sent GitHub no upload-pack call"
    );
    for body in &bodies {
        let shown = String::from_utf8_lossy(body);
        ensure!(
            contains(body, b"command=fetch") && !contains(body, b"command=ls-refs"),
            "a refresh call is not a protocol v2 fetch alone: {shown}"
        );
        ensure!(
            !contains(body, b"include-tag"),
            "a refresh call sweeps tags: {shown}"
        );
        let wants = body.windows(5).filter(|window| window == b"want ").count();
        ensure!(
            wants == 1 && contains(body, format!("want {sha}").as_bytes()),
            "a refresh call wants more than {sha}: {shown}"
        );
    }
    for call in fixture.refreshes(&sha) {
        ensure!(
            call.split_whitespace().any(|word| word == "--no-tags")
                && !call.contains("refs/heads")
                && !call.contains("refs/tags")
                && !call.contains('*'),
            "the refresh is not a fetch of the want ref alone with no tags: `git {call}`"
        );
    }
    Ok(())
}

/// #327: jobs fetch a commit of `acme/widgets` and of `acme/secret` through
/// the cache with [`ADMIN`], so the warm-up warms both mirrors; answers how
/// many requests GitHub had got by then.
async fn jobs_use_both(fixture: &Fixture) -> Result<usize> {
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;
    let job = fixture.client(ADMIN, SECRET).await?;
    fixture.fetched(&job, &fixture.secret, false).await?;
    Ok(lock(&fixture.github.seen).len())
}

/// #327: pushes a commit to `main` of `acme/widgets` and of `acme/secret`,
/// neither public, and waits until a warm-up has fetched each into its
/// mirror; answers the two commits.
async fn warmed_both(fixture: &Fixture) -> Result<(String, String)> {
    let widgets = commit(&fixture.run, &fixture.widgets, "two").await?;
    let secret = commit(&fixture.run, &fixture.secret_repository, "declassified").await?;
    for (repo, sha) in [(WIDGETS, &widgets), (SECRET, &secret)] {
        fixture
            .until_mirror_of_has(
                repo,
                sha,
                SOON,
                &format!(
                    "no warm-up fetched main's new head into the mirror of private {OWNER}/{repo}"
                ),
            )
            .await
            .with_context(|| fixture.github.app_report())?;
    }
    Ok((widgets, secret))
}

/// #327 AC2, modelled on #321's scan: no token the App minted (as sent, or
/// as the header's base64), no JWT the cache signed and no line of the
/// App's key is in a file under the test's directory, its key's own folder
/// aside (the cache root, the jobs' checkouts and the git commands the
/// cache ran, `git-calls`, among them), in a mirror's `config --local
/// --list` or `remote -v`, in what a runner is given or in a log line; and
/// no mirror's config, runner argument or log line has an extra header or
/// a credential helper.
async fn nothing_leaked(fixture: &Fixture, captured: &Captured) -> Result<()> {
    let app = fixture.github.app()?;
    let mut secrets: Vec<String> = lock(&app.minted)
        .iter()
        .flat_map(|minted| [minted.token.clone(), credential(&minted.token)])
        .collect();
    ensure!(
        !secrets.is_empty(),
        "the App minted no token, so there is nothing to look for"
    );
    secrets.extend(lock(&app.jwts).iter().cloned());
    let key = fixture.app_key.as_deref().context("the cache has no App")?;
    secrets.extend(
        key.lines()
            .filter(|line| !line.starts_with("-----"))
            .take(3)
            .map(str::to_owned),
    );
    let app_dir = fixture.app_dir.as_deref().context("the cache has no App")?;

    settled_files_under(&fixture.root).await?;
    for file in walk(&fixture.run.dir)?.0 {
        if file.starts_with(app_dir) {
            continue;
        }
        let Some(bytes) = read_unless_gone(&file)? else {
            continue;
        };
        for secret in &secrets {
            ensure!(
                !contains(&bytes, secret.as_bytes()),
                "an App token, a JWT or a line of the App's key is in {}",
                file.display()
            );
        }
    }
    let mut scanned = 0;
    for repo in [WIDGETS, SECRET] {
        let mirror = fixture.mirror(repo);
        if !mirror.join("HEAD").is_file() {
            continue;
        }
        scanned += 1;
        let config = run_git(&fixture.run, &mirror, &["config", "--local", "--list"]).await?;
        let remotes = run_git(&fixture.run, &mirror, &["remote", "-v"]).await?;
        for key in ["credential.", "extraheader"] {
            ensure!(
                !config.to_lowercase().contains(key),
                "the mirror of {OWNER}/{repo} configures `{key}`:\n{config}"
            );
        }
        for secret in &secrets {
            ensure!(
                !config.contains(secret.as_str()) && !remotes.contains(secret.as_str()),
                "an App token, a JWT or a line of the App's key is in the config or remotes of the mirror of {OWNER}/{repo}"
            );
        }
    }
    ensure!(scanned > 0, "there is no mirror to scan");
    let runner = fixture.cache.runner_args().join("\n");
    for key in ["credential.", "extraheader"] {
        ensure!(
            !runner.to_lowercase().contains(key),
            "a runner is given `{key}`: {runner}"
        );
    }
    let lines = captured.lines();
    for secret in &secrets {
        ensure!(
            !runner.contains(secret.as_str()),
            "an App token, a JWT or a line of the App's key is in what a runner is given"
        );
        ensure!(
            !lines.contains(secret.as_str()),
            "an App token, a JWT or a line of the App's key is in the log:\n{lines}"
        );
    }
    for key in ["extraheader", "credential.helper"] {
        ensure!(
            !lines.to_lowercase().contains(key),
            "a log line names `{key}`:\n{lines}"
        );
    }
    Ok(())
}

/// #327 AC1: with the App, a warm-up of a private repository a job used
/// within the window fetches the tips its mirror lacks with the App's
/// token. Neither `acme/widgets` nor `acme/secret` is public, so GitHub
/// refuses both a request with no credential (after which #326 stops
/// warming them). Every request of the cache's own for them after the jobs'
/// fetches carries the App's token: never none, never a job's. The two
/// mirrors' warm-ups share one token, held between warm-ups rather than
/// minted for each (it lasts an hour). A job's own token still decides what
/// the job reads: [`READER`] gets GitHub's 404 for `acme/secret`'s warmed
/// commit.
#[tokio::test]
async fn a_private_repository_a_job_used_is_warmed_with_the_app_token() -> Result<()> {
    let Some(run) = rerun("a_private_repository_a_job_used_is_warmed_with_the_app_token")? else {
        return Ok(());
    };
    let fixture = app_fixture(run, |config| config.with_warm_interval(WARM)).await?;
    let mark = jobs_use_both(&fixture).await?;
    let (_, secret) = warmed_both(&fixture).await?;
    // More warm-ups, each with the token already minted.
    tokio::time::sleep(WARM * 4).await;

    for repo in [WIDGETS, SECRET] {
        let own = fixture.github.own_requests(repo, mark);
        ensure!(
            !own.is_empty(),
            "the cache sent GitHub nothing of its own for {OWNER}/{repo}"
        );
        for (_, credential) in &own {
            ensure!(
                credential
                    .as_deref()
                    .is_some_and(|credential| fixture.github.app_token(credential).is_some()),
                "a warm-up request for {OWNER}/{repo} carried {}, not the App's token",
                fixture.github.describe(credential.as_deref())
            );
        }
    }
    let mints = fixture.github.mints();
    ensure!(
        mints == 1,
        "the warm-ups of two mirrors minted {mints} App token(s), not one held while it lasts"
    );
    let (status, _) = fixture
        .upload_pack(READER, SECRET, &secret, Encoding::Identity)
        .await?;
    ensure!(
        status == 404,
        "a job whose token cannot read {OWNER}/{SECRET} got {status} for its warmed commit, not GitHub's 404"
    );
    Ok(())
}

/// #327 AC2: after warm-ups of two private mirrors with the App's token,
/// the token, the JWT it was minted with and the App's key are nowhere a
/// job or the disk could keep them ([`nothing_leaked`]).
#[tokio::test]
async fn no_app_token_or_key_reaches_a_file_a_mirrors_config_a_runner_or_a_log_line() -> Result<()>
{
    let Some(run) =
        rerun("no_app_token_or_key_reaches_a_file_a_mirrors_config_a_runner_or_a_log_line")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = app_fixture(run, |config| config.with_warm_interval(WARM)).await?;
    jobs_use_both(&fixture).await?;
    warmed_both(&fixture).await?;
    nothing_leaked(&fixture, &captured).await
}

/// #327 AC3: a 401, 403 or 404 to a warm-up with the App's token backs off
/// as a failure and is retried, never skipped until the agent restarts as a
/// refusal of no credential is (#326); each is a warning that names the
/// repository and the status; and nothing leaks. For each status in turn:
/// while GitHub refuses the App's tokens with it, the gaps between refused
/// warm-ups of `acme/widgets` grow (the one after the third in a row is at
/// least three intervals; with no backoff it is at most two); once GitHub
/// takes the token again, a warm-up fetches the commit pushed meanwhile.
/// Then the scan of AC2 ([`nothing_leaked`]).
#[tokio::test]
async fn a_401_403_or_404_to_the_app_token_backs_off_is_retried_and_leaks_nothing() -> Result<()> {
    let Some(run) =
        rerun("a_401_403_or_404_to_the_app_token_backs_off_is_retried_and_leaks_nothing")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = app_fixture(run, |config| config.with_warm_interval(WARM)).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;
    let app = fixture.github.app()?;

    for status in [401_u16, 403, 404] {
        let mark = lock(&app.refused).len();
        *lock(&app.refusing) = Some(status);
        let deadline = Instant::now() + Duration::from_secs(30);
        let refused = loop {
            let refused = fixture.github.refused_runs(status, mark);
            if refused.len() >= 4 {
                break refused;
            }
            ensure!(
                Instant::now() < deadline,
                "{} warm-up(s) of {OWNER}/{WIDGETS} with the App's token were refused with {status} in 30s; expected 4. {}",
                refused.len(),
                fixture.github.app_report()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let gaps: Vec<Duration> = refused
            .windows(2)
            .map(|pair| pair[1].duration_since(pair[0]))
            .collect();
        ensure!(
            gaps[2] >= WARM * 3,
            "the warm-up after the third {status} in a row came {:?} after it, the gaps {gaps:?} for a {WARM:?} interval: no backoff",
            gaps[2]
        );
        captured
            .warning(
                &format!("naming {OWNER}/{WIDGETS} and the {status}"),
                |line| line.contains(&format!("{OWNER}/{WIDGETS}")) && names_status(line, status),
            )
            .await?;

        let new = commit(&fixture.run, &fixture.widgets, &format!("after {status}")).await?;
        *lock(&app.refusing) = None;
        fixture
            .until_mirror_has(
                &new,
                Duration::from_secs(40),
                &format!(
                    "no warm-up succeeded once GitHub took the App's token again after {status}"
                ),
            )
            .await?;
    }
    nothing_leaked(&fixture, &captured).await
}

/// Whether the log `line` names the HTTP `status` after its timestamp, as a
/// number of its own (not part of a longer one, a duration or a time).
fn names_status(line: &str, status: u16) -> bool {
    let code = status.to_string();
    let message = line.split_once(' ').map_or(line, |(_, message)| message);
    message.match_indices(&code).any(|(at, _)| {
        let before = message[..at].chars().next_back();
        let after = message[at + code.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_digit() || c == '.')
            && !after.is_some_and(|c| c.is_ascii_digit())
    })
}

/// #327: the App's token is renewed before it expires. Here the stand-in's
/// tokens last [`SHORT_TOKEN`] (GitHub's an hour), and an expired one is
/// refused. A warm-up fetches a commit pushed while the first token is
/// current; once that token has expired, a warm-up fetches one pushed then,
/// with a newer token; and no request ever carries a token past its expiry.
#[tokio::test]
async fn the_app_token_is_renewed_before_it_expires() -> Result<()> {
    let Some(run) = rerun("the_app_token_is_renewed_before_it_expires")? else {
        return Ok(());
    };
    let fixture = app_fixture(run, |config| config.with_warm_interval(WARM)).await?;
    let app = fixture.github.app()?;
    *lock(&app.lifetime) = SHORT_TOKEN;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;

    let first = commit(&fixture.run, &fixture.widgets, "two").await?;
    fixture
        .until_mirror_has(
            &first,
            SOON,
            "no warm-up fetched main's new head into the private mirror with the App's first token",
        )
        .await
        .with_context(|| fixture.github.app_report())?;
    let expires = lock(&app.minted)
        .first()
        .map(|minted| minted.expires)
        .context("the App minted no token")?;
    let left = (expires - chrono::Utc::now()).to_std().unwrap_or_default();
    tokio::time::sleep(left + Duration::from_secs(1)).await;

    let second = commit(&fixture.run, &fixture.widgets, "three").await?;
    fixture
        .until_mirror_has(
            &second,
            SOON,
            "no warm-up fetched main's new head once the App's first token had expired",
        )
        .await
        .with_context(|| fixture.github.app_report())?;
    let mints = fixture.github.mints();
    ensure!(
        mints >= 2,
        "the App minted {mints} token(s) though the first expired while the test ran"
    );
    let expired = lock(&app.expired).len();
    ensure!(
        expired == 0,
        "{expired} request(s) of the cache's own carried an App token past its expiry"
    );
    Ok(())
}

/// #327 (handoff-A ruling 4): a warm-up whose token cannot be minted backs
/// off as a failure, and never goes to GitHub without the token instead
/// (GitHub would refuse that, and #326 would then stop warming the
/// repository until the agent restarts). While the token endpoint answers
/// 500, the gaps between attempts to mint grow and the cache sends GitHub
/// nothing of its own for `acme/widgets`; once a token can be minted, a
/// warm-up fetches the commit pushed meanwhile.
#[tokio::test]
async fn a_failed_mint_backs_off_and_no_warm_up_goes_without_the_token() -> Result<()> {
    let Some(run) = rerun("a_failed_mint_backs_off_and_no_warm_up_goes_without_the_token")? else {
        return Ok(());
    };
    let fixture = app_fixture(run, |config| config.with_warm_interval(WARM)).await?;
    let app = fixture.github.app()?;
    *lock(&app.failing) = Some(500);
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &fixture.commits[1], false).await?;
    let mark = lock(&fixture.github.seen).len();
    let tried = lock(&app.attempts).len();

    let deadline = Instant::now() + Duration::from_secs(30);
    let attempts = loop {
        let attempts = runs(lock(&app.attempts).get(tried..).unwrap_or_default());
        if attempts.len() >= 4 {
            break attempts;
        }
        ensure!(
            Instant::now() < deadline,
            "{} warm-up(s) of {OWNER}/{WIDGETS} asked the App's token endpoint in 30s while it failed; expected 4",
            attempts.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let gaps: Vec<Duration> = attempts
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]))
        .collect();
    ensure!(
        gaps[2] >= WARM * 3,
        "the attempt to mint after the third failure in a row came {:?} after it, the gaps {gaps:?} for a {WARM:?} interval: no backoff",
        gaps[2]
    );
    let without = fixture.github.own_requests(WIDGETS, mark);
    ensure!(
        without.is_empty(),
        "while no App token could be minted, the cache sent GitHub {} request(s) of its own for {OWNER}/{WIDGETS}, the first with {}",
        without.len(),
        fixture.github.describe(
            without
                .first()
                .and_then(|(_, credential)| credential.as_deref())
        )
    );

    let new = commit(&fixture.run, &fixture.widgets, "two").await?;
    *lock(&app.failing) = None;
    fixture
        .until_mirror_has(
            &new,
            Duration::from_secs(40),
            "no warm-up succeeded once the App's token could be minted again",
        )
        .await
        .with_context(|| fixture.github.app_report())
}

/// #327: the App's settings (`GRIDOPS_AGENT_GIT_CACHE_APP_ID`,
/// `…_APP_INSTALLATION_ID` and `…_APP_KEY_FILE`, read through
/// `git_cache::app_settings`) are all or nothing. None set: no App, and
/// nothing logged, so the cache warms as before (#326). All set, the key
/// file an RSA key: the App, with no warning. Anything else (one missing,
/// an id that is not a number, a key file that is missing or holds no RSA
/// key): no App, and a warning naming the setting at fault, never the key
/// file's content. No line ever holds the key. It never stops the agent.
/// It reruns in a process of its own, as the end-to-end tests do, so its
/// log holds only what `app_settings` logs (tracing's level and interest
/// caches are process-wide, so a subscriber scoped to one test's thread
/// misses events while other tests run).
#[test]
fn the_app_settings_are_all_or_nothing_and_a_wrong_one_is_named_never_the_key() -> Result<()> {
    let Some(run) =
        rerun("the_app_settings_are_all_or_nothing_and_a_wrong_one_is_named_never_the_key")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    app_settings_cases(&run.dir, &captured)
}

/// The cases of the test above, its files in `dir`, its log `captured`.
fn app_settings_cases(dir: &Path, captured: &Captured) -> Result<()> {
    const NOT_A_KEY: &str = "ghs_0327NotAKeyButASecretAllTheSame";
    let (_, pem) = app_key()?;
    let key_line = pem
        .lines()
        .nth(1)
        .context("the key's PEM has no body")?
        .to_owned();
    let key_file = dir.join("key.pem");
    fs::write(&key_file, &pem)?;
    let not_a_key = dir.join("not-a-key.pem");
    fs::write(&not_a_key, format!("{NOT_A_KEY}\n"))?;
    let missing = dir.join("missing.pem");
    let path = |file: &Path| {
        file.to_str()
            .map(str::to_owned)
            .context("a path is not UTF-8")
    };
    let (key_file, not_a_key, missing) = (path(&key_file)?, path(&not_a_key)?, path(&missing)?);
    // Whether `app_settings` gives an App, and what it logged.
    let settings = |id: Option<&str>, installation: Option<&str>, file: Option<&str>| {
        let mark = lock(&captured.0).len();
        let app = git_cache::app_settings(id, installation, file).is_some();
        let log =
            String::from_utf8_lossy(lock(&captured.0).get(mark..).unwrap_or_default()).into_owned();
        (app, log)
    };

    let (app, log) = settings(None, None, None);
    ensure!(!app, "no App setting gave an App");
    ensure!(log.is_empty(), "no App setting logged:\n{log}");
    let (app, log) = settings(Some(APP_ID), Some(INSTALLATION_ID), Some(&key_file));
    ensure!(
        app,
        "the three App settings, the key an RSA key, gave no App; it logged:\n{log}"
    );
    ensure!(
        !log.contains(" WARN "),
        "the three App settings warned:\n{log}"
    );
    ensure!(
        !log.contains(&key_line),
        "a line of the App's key is in the log:\n{log}"
    );

    for (id, installation, file, named, case) in [
        (
            Some(APP_ID),
            Some(INSTALLATION_ID),
            None,
            APP_KEY_SETTING,
            "no key file",
        ),
        (
            None,
            Some(INSTALLATION_ID),
            Some(key_file.as_str()),
            APP_ID_SETTING,
            "no App id",
        ),
        (
            Some(APP_ID),
            None,
            Some(key_file.as_str()),
            APP_INSTALLATION_SETTING,
            "no installation",
        ),
        (
            Some("twelve"),
            Some(INSTALLATION_ID),
            Some(key_file.as_str()),
            APP_ID_SETTING,
            "an App id that is not a number",
        ),
        (
            Some(APP_ID),
            Some("six"),
            Some(key_file.as_str()),
            APP_INSTALLATION_SETTING,
            "an installation id that is not a number",
        ),
        (
            Some(APP_ID),
            Some(INSTALLATION_ID),
            Some(missing.as_str()),
            APP_KEY_SETTING,
            "a key file that is not there",
        ),
        (
            Some(APP_ID),
            Some(INSTALLATION_ID),
            Some(not_a_key.as_str()),
            APP_KEY_SETTING,
            "a key file that holds no RSA key",
        ),
    ] {
        let (app, log) = settings(id, installation, file);
        ensure!(!app, "{case}: the App settings gave an App");
        ensure!(
            log.lines()
                .any(|line| line.contains(" WARN ") && line.contains(named)),
            "{case}: no warning names {named}; the log:\n{log}"
        );
        ensure!(
            !log.contains(NOT_A_KEY) && !log.contains(&key_line),
            "{case}: the key file's content is in the log:\n{log}"
        );
    }
    Ok(())
}

/// #327: `docs/fleet-agent.md`'s settings table has a row for each of the
/// App's settings, and the docs say how the key reaches the agent on Linux
/// (systemd's `LoadCredential=`, handoff-A finding 7).
#[test]
fn the_app_settings_and_the_keys_source_are_documented() -> Result<()> {
    const DOC: &str = include_str!("../../../docs/fleet-agent.md");
    for name in [APP_ID_SETTING, APP_INSTALLATION_SETTING, APP_KEY_SETTING] {
        ensure!(
            DOC.lines()
                .any(|line| line.starts_with(&format!("| `{name}` |"))),
            "docs/fleet-agent.md's settings table has no row for {name}"
        );
    }
    ensure!(
        DOC.contains("LoadCredential="),
        "docs/fleet-agent.md does not say how the App's key reaches the agent (systemd's LoadCredential=)"
    );
    Ok(())
}

/// #385: commits [`MANY_FILES`] files under `big/` to `acme/widgets`;
/// answers the commit.
async fn many_files(fixture: &Fixture) -> Result<String> {
    let big = fixture.widgets.work.join("big");
    fs::create_dir_all(&big)?;
    for index in 0..MANY_FILES {
        fs::write(
            big.join(format!("file-{index}.txt")),
            format!("file {index}\n"),
        )?;
    }
    commit(&fixture.run, &fixture.widgets, "many files").await
}

/// #385: what the cache logged at info or warning about fetches it passed
/// through, for a message.
fn passed_lines(captured: &Captured) -> Vec<String> {
    captured.logged(|line| line.contains("passed a fetch") || line.contains("passed through"))
}

/// #385: a partial clone's checkout (`actions/checkout` with
/// `filter: blob:none` and a sparse checkout) fetches the blobs of thousands
/// of files at once, on demand, after its depth-1 fetch. The mirror holds
/// them all since that fetch, so it answers them, quickly: the job's fetch
/// of the blobs never reaches GitHub, though it asks for no depth (a full
/// fetch, which needs history only of commits) from a shallow mirror.
#[tokio::test]
async fn a_partial_clones_checkout_of_thousands_of_blobs_is_served_from_the_mirror() -> Result<()> {
    let Some(run) =
        rerun("a_partial_clones_checkout_of_thousands_of_blobs_is_served_from_the_mirror")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture(run).await?;
    let sha = many_files(&fixture).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    let refspec = format!("+{sha}:refs/remotes/origin/main");
    fixture
        .checkout_fetch(
            &job,
            &[
                "--no-tags",
                "--prune",
                "--no-recurse-submodules",
                "--filter=blob:none",
                "--depth=1",
                "origin",
                &refspec,
            ],
        )
        .await?;
    ensure!(
        fixture.mirror_is_shallow().await?,
        "the premise is wrong: the depth-1 fetch left the mirror whole"
    );
    succeed(fixture.runner_git(&job, &["sparse-checkout", "set", "--cone", "big"])).await?;
    let reached = fixture.github.job_fetch_calls();
    let began = Instant::now();
    succeed(fixture.runner_git(
        &job,
        &[
            "-c",
            "protocol.version=2",
            "checkout",
            "-q",
            "--force",
            "-B",
            "main",
            "refs/remotes/origin/main",
        ],
    ))
    .await?;
    let took = began.elapsed();
    let files = fs::read_dir(job.join("big"))?.count();
    ensure!(
        files == MANY_FILES,
        "the checkout holds {files} of the {MANY_FILES} files"
    );
    let missing = run_git(
        &fixture.run,
        &job,
        &[
            "rev-list",
            "--objects",
            "--missing=print",
            "HEAD",
            "--",
            "big",
        ],
    )
    .await?;
    ensure!(
        !missing.lines().any(|line| line.starts_with('?')),
        "blobs of big/ are still missing after the checkout"
    );
    ensure!(
        fixture.github.job_fetch_calls() == reached,
        "the checkout's fetch of {MANY_FILES} blobs reached GitHub: the mirror did not answer it; the cache said: {:?}",
        passed_lines(&captured)
    );
    let served = captured.logged(|line| line.contains("served a full, filter blob:none fetch"));
    ensure!(
        served.len() == 1,
        "expected one full, filtered fetch served from the mirror, got {served:?}"
    );
    ensure!(
        took < SOON,
        "the checkout took {took:?}: the mirror answered slowly"
    );
    Ok(())
}

/// #385: serving blobs and trees from a mirror whose history is not verified
/// loosens no access control. A partial clone's on-demand fetch of a private
/// repository's blobs and trees, asked for by their exact ids from a mirror
/// that holds them, gets GitHub's refusal and no objects when the job's token
/// may not read the repository: GitHub is asked before the mirror is read,
/// whatever the fetch wants.
#[tokio::test]
async fn blobs_and_trees_asked_for_by_id_are_refused_to_a_token_that_may_not_read_the_repository()
-> Result<()> {
    let Some(run) = rerun(
        "blobs_and_trees_asked_for_by_id_are_refused_to_a_token_that_may_not_read_the_repository",
    )?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let secret = fixture.client(ADMIN, SECRET).await?;
    fixture.fetched(&secret, &fixture.secret, false).await?;
    let mirror = fixture.mirror(SECRET);
    let listed = run_git(
        &fixture.run,
        &mirror,
        &["ls-tree", "-r", "-t", &fixture.secret],
    )
    .await?;
    // `<mode> <type> <oid>\t<path>`: every blob and tree of the commit.
    let objects: Vec<String> = listed
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2).map(str::to_owned))
        .collect();
    ensure!(
        listed.contains(" blob ") && !objects.is_empty(),
        "the premise is wrong: the private mirror holds no blobs for the commit: {listed}"
    );
    let blob_fetch = |objects: &[String]| -> Vec<String> {
        ["thin-pack", "no-progress", "ofs-delta", "filter blob:none"]
            .iter()
            .map(|argument| (*argument).to_owned())
            .chain(objects.iter().map(|oid| format!("want {oid}")))
            .chain(["done".to_owned()])
            .collect()
    };

    // The control: a token that may read it gets the objects from the mirror.
    let (status, body) = fixture
        .request(ADMIN, SECRET, &blob_fetch(&objects), Encoding::Identity)
        .await?;
    ensure!(
        status == 200 && contains(&body, b"packfile"),
        "the cache did not serve the blobs to a token that may read them: {status} {}",
        String::from_utf8_lossy(&body)
    );

    for (token, expected) in [(REVOKED, 401), (READER, 404)] {
        let (status, body) = fixture
            .request(token, SECRET, &blob_fetch(&objects), Encoding::Identity)
            .await?;
        ensure!(
            status == expected,
            "GitHub answers {expected} for {OWNER}/{SECRET} with this token; the cache answered {status}: {}",
            String::from_utf8_lossy(&body)
        );
        ensure!(
            !contains(&body, b"packfile"),
            "the cache served blobs of {OWNER}/{SECRET} to a token GitHub refuses"
        );
    }
    Ok(())
}

/// #385: blobs a shallow mirror lacks, asked for by a partial clone with no
/// depth, are fetched into it from GitHub, and served from it; the cache's
/// own fetch, cut short twice on a lossy link, is tried again until GitHub
/// answers, rather than passing the job's fetch to GitHub.
#[tokio::test]
async fn blobs_the_mirror_lacks_are_fetched_into_it_retried_when_cut_short_and_served() -> Result<()>
{
    let Some(run) =
        rerun("blobs_the_mirror_lacks_are_fetched_into_it_retried_when_cut_short_and_served")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        config.with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let (old, new) = (fixture.commits[0].clone(), fixture.commits[1].clone());
    let job = fixture.client(ADMIN, WIDGETS).await?;
    let refspec = format!("+{new}:refs/remotes/origin/main");
    fixture
        .checkout_fetch(
            &job,
            &[
                "--no-tags",
                "--filter=blob:none",
                "--depth=1",
                "origin",
                &refspec,
            ],
        )
        .await?;
    let blob = run_git(
        &fixture.run,
        &fixture.widgets.bare,
        &["rev-parse", &format!("{old}:notes.txt")],
    )
    .await?;
    let mut has = git(&fixture.run, &fixture.mirror(WIDGETS));
    has.args(["cat-file", "-e", &blob]);
    ensure!(
        fixture.mirror_is_shallow().await? && !output(has).await?.status.success(),
        "the premise is wrong: the mirror is whole, or holds the older commit's blob {blob}"
    );
    // Its first attempt, and its second, are cut short; the third answered.
    fixture.github.stall(
        &blob,
        &[Treatment::Reset, Treatment::Reset, Treatment::Answer],
    );
    let reached = fixture.github.job_fetch_calls();
    let arguments = fetch_arguments(&blob, &[&format!("shallow {new}"), "filter blob:none"]);
    let (status, body) = fixture.job_request(ADMIN, WIDGETS, &arguments).await?;
    ensure!(
        status == 200 && pack_objects(&body) == Some(1),
        "the job did not get the blob: {status} {}",
        String::from_utf8_lossy(&body)
    );
    ensure!(
        fixture.github.job_fetch_calls() == reached,
        "the job's fetch of the blob was passed to GitHub; the cache said: {:?}\nits git calls: {:?}",
        passed_lines(&captured),
        fixture.calls()
    );
    ensure!(
        fixture.github.stalled() >= 3,
        "GitHub got {} of the cache's fetches of the blob: two cut short, then one answered, were expected",
        fixture.github.stalled()
    );
    for attempt in ["attempt 1 of 3", "attempt 2 of 3"] {
        ensure!(
            !captured
                .logged(|line| line.contains(attempt) && line.contains("trying again"))
                .is_empty(),
            "no line says the cache tried the fetch again after its {attempt}; the log:\n{}",
            captured.lines()
        );
    }
    Ok(())
}

/// #385: a fetch the cache passes to GitHub whose answer is cut short, or
/// is a 5xx or 429, is asked for again, and the job gets GitHub's whole
/// answer, the same as straight from GitHub; a 4xx refusal is relayed at
/// once, never asked for again.
#[tokio::test]
async fn a_fetch_passed_through_is_asked_for_again_when_cut_short_or_failing_and_a_refusal_is_not()
-> Result<()> {
    let Some(run) = rerun(
        "a_fetch_passed_through_is_asked_for_again_when_cut_short_or_failing_and_a_refusal_is_not",
    )?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        config
            .with_request_refresh_limit(Duration::ZERO)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let arguments = fetch_arguments(&sha, &["deepen 1"]);
    let direct = fixture
        .direct_request(ADMIN, WIDGETS, fetch_body(&arguments))
        .await?;
    ensure!(
        direct.0 == 200 && pack_objects(&direct.1).is_some(),
        "the premise is wrong: GitHub answered the fetch with no pack: {}",
        direct.0
    );
    // The cache's own fetch of the commit is held for the whole test: the
    // mirror never has it, so each job's fetch of it goes to GitHub.
    fixture.github.stall(&sha, &[Treatment::Hold]);
    for (what, faults) in [
        ("cut short", vec![JobFault::Cut]),
        (
            "a 502, then cut short",
            vec![JobFault::Status(502), JobFault::Cut],
        ),
        ("a 429", vec![JobFault::Status(429)]),
    ] {
        fixture.github.fault_jobs(&faults);
        let reached = fixture.github.job_fetch_calls();
        let through = fixture.job_request(ADMIN, WIDGETS, &arguments).await?;
        same_answer(&format!("GitHub's answer {what}"), &through, &direct)?;
        let asked = fixture.github.job_fetch_calls() - reached;
        ensure!(
            asked == faults.len() + 1,
            "GitHub's answer {what}: the cache asked GitHub {asked} time(s), not {}",
            faults.len() + 1
        );
    }
    fixture.github.fault_jobs(&[JobFault::Status(404)]);
    let reached = fixture.github.job_fetch_calls();
    let (status, body) = fixture.job_request(ADMIN, WIDGETS, &arguments).await?;
    ensure!(
        status == 404 && contains(&body, b"answers 404"),
        "GitHub's 404 was not relayed: {status} {}",
        String::from_utf8_lossy(&body)
    );
    ensure!(
        fixture.github.job_fetch_calls() == reached + 1,
        "the cache asked GitHub again after its 404"
    );
    let warned = captured.lines();
    ensure!(
        warned.lines().any(|line| line.contains(" WARN ")
            && line.contains("passed a fetch")
            && line.contains("after 2 attempts")),
        "no warning says a fetch was passed to GitHub after 2 attempts; the log:\n{warned}"
    );
    Ok(())
}

/// #385: answers held for a retry are capped in number, so the agent's memory
/// stays bounded however many jobs pass fetches through at once. With no
/// answer allowed to be held, a fetch passed through is relayed as it comes,
/// as before #385: the job still gets GitHub's whole answer, GitHub is asked
/// once, and the cache warns that it could not ask again.
#[tokio::test]
async fn past_the_cap_on_held_answers_a_fetch_passed_through_is_relayed_as_it_comes() -> Result<()>
{
    let Some(run) =
        rerun("past_the_cap_on_held_answers_a_fetch_passed_through_is_relayed_as_it_comes")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        config
            .with_request_refresh_limit(Duration::ZERO)
            .with_pass_through_held(0)
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let arguments = fetch_arguments(&sha, &["deepen 1"]);
    let direct = fixture
        .direct_request(ADMIN, WIDGETS, fetch_body(&arguments))
        .await?;
    ensure!(
        direct.0 == 200,
        "the premise is wrong: GitHub answered {}",
        direct.0
    );
    let reached = fixture.github.job_fetch_calls();
    let through = fixture.job_request(ADMIN, WIDGETS, &arguments).await?;
    same_answer("the answer", &through, &direct)?;
    ensure!(
        fixture.github.job_fetch_calls() == reached + 1,
        "GitHub was asked {} times for one fetch relayed as it comes",
        fixture.github.job_fetch_calls() - reached
    );
    captured
        .warning("that the answer could not be held", |line| {
            line.contains("passed a fetch") && line.contains("answers are held already")
        })
        .await?;
    Ok(())
}

/// #385: GitHub's answer to a fetch passed through that is larger than the
/// buffer still reaches the job whole: what was held, then the rest as it
/// comes; and the cache warns that it could no longer ask for it again.
#[tokio::test]
async fn an_answer_over_the_pass_through_buffer_reaches_the_job_whole() -> Result<()> {
    const BUFFER: usize = 64;
    let Some(run) = rerun("an_answer_over_the_pass_through_buffer_reaches_the_job_whole")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        config
            .with_request_refresh_limit(Duration::ZERO)
            .with_pass_through_buffer(BUFFER)
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let arguments = fetch_arguments(&sha, &["deepen 1"]);
    let direct = fixture
        .direct_request(ADMIN, WIDGETS, fetch_body(&arguments))
        .await?;
    ensure!(
        direct.0 == 200 && direct.1.len() > 4 * BUFFER,
        "the premise is wrong: GitHub's answer is {} bytes, {}",
        direct.1.len(),
        direct.0
    );
    fixture.github.stall(&sha, &[Treatment::Hold]);
    let through = fixture.job_request(ADMIN, WIDGETS, &arguments).await?;
    same_answer("the answer", &through, &direct)?;
    captured
        .warning("that the answer was over the buffer", |line| {
            line.contains("passed a fetch") && line.contains(&format!("{BUFFER} byte buffer"))
        })
        .await?;
    Ok(())
}

/// #401: a job's `git fetch`es of `acme/widgets` through the cache, up to the
/// point where the only connection left to make is the refresh's: the proxy
/// keeps the connection it made for the first one, and uses it for the next
/// job's requests. Answers the next job's checkout and how many connections
/// GitHub was opened so far.
async fn connected(fixture: &Fixture) -> Result<(PathBuf, usize)> {
    let first = fixture.client(ADMIN, WIDGETS).await?;
    fixture
        .fetched(&first, &fixture.commits[0].clone(), false)
        .await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    Ok((job, fixture.github.door.count()))
}

/// #401: that `job` got `sha` from the mirror, not from GitHub (which got
/// `passed` fetches of a job's before it), and that GitHub was asked for its
/// objects once.
async fn served_after_one_fetch(
    fixture: &Fixture,
    job: &Path,
    sha: &str,
    passed: usize,
) -> Result<()> {
    fixture.checked_out(job, &fixture.widgets.bare, sha).await?;
    ensure!(
        fixture.github.job_fetch_calls() == passed,
        "the job's fetch of {sha} was passed to GitHub, not served from the mirror"
    );
    ensure!(
        fixture.github.fetches(sha) == 1,
        "GitHub was asked for {sha}'s objects {} times, not once",
        fixture.github.fetches(sha)
    );
    Ok(())
}

/// #401: that the refresh's info line says how many connections it needed.
fn says_two_connection_attempts(captured: &Captured) -> Result<()> {
    ensure!(
        !captured
            .logged(|line| {
                line.contains(&format!("{OWNER}/{WIDGETS}"))
                    && line.contains("into its mirror")
                    && line.contains("2 connection attempts")
            })
            .is_empty(),
        "no line says the refresh of {OWNER}/{WIDGETS} needed 2 connection attempts; the log:\n{}",
        captured.lines()
    );
    Ok(())
}

/// #401: GitHub accepts the refresh's connection and never answers its TLS
/// handshake. With the production bound, 10 to 15 s, it is given up and the
/// refresh is tried on a new connection, which GitHub answers: the job that
/// waited is served from the mirror, well inside the 60 s request limit. The
/// log says it took 2 connection attempts, and holds no token.
#[tokio::test]
async fn a_refresh_whose_tls_handshake_hangs_is_served_on_a_new_connection_after_the_default_bound()
-> Result<()> {
    let Some(run) = rerun(
        "a_refresh_whose_tls_handshake_hangs_is_served_on_a_new_connection_after_the_default_bound",
    )?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        config.with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let (job, mark) = connected(&fixture).await?;
    let passed = fixture.github.job_fetch_calls();
    fixture.github.door.hang(&[true]);
    let answered = fixture
        .fetched_within(&job, &sha, Duration::from_secs(25))
        .await;
    let opened = fixture.github.door.since(mark);
    answered.context(format!(
        "the refresh's TLS handshake hung and it was not served on a new connection; the connections GitHub was opened: {opened:?}"
    ))?;
    let [hung, next] = opened.as_slice() else {
        anyhow::bail!("expected the hung connection and one more, got {opened:?}");
    };
    ensure!(
        hung.hung && !next.hung,
        "not hung, then answered: {opened:?}"
    );
    let gap = next.at.duration_since(hung.at);
    ensure!(
        gap + SLACK / 4 >= Duration::from_secs(10) && gap <= Duration::from_secs(15) + SLACK,
        "the hung connection was given up after {gap:?}, not 10 to 15 s"
    );
    served_after_one_fetch(&fixture, &job, &sha, passed).await?;
    says_two_connection_attempts(&captured)?;
    let lines = captured.lines();
    ensure!(
        !lines.contains(ADMIN) && !lines.contains(&credential(ADMIN)),
        "the job's token is in the log"
    );
    Ok(())
}

/// #401: the bound covers the whole TLS handshake, not only the wait for
/// GitHub's first byte: a refresh's connection whose handshake GitHub starts
/// to answer and never finishes is given up at the bound as well, and the job
/// is served from the mirror over a new one. The `git fetch` given up leaves no
/// helper behind that holds the hung connection open.
#[tokio::test]
async fn a_refresh_whose_tls_handshake_stops_halfway_is_served_on_a_new_connection() -> Result<()> {
    let Some(run) =
        rerun("a_refresh_whose_tls_handshake_stops_halfway_is_served_on_a_new_connection")?
    else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| {
        config
            .with_connect_bound(BOUND)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let (job, mark) = connected(&fixture).await?;
    let passed = fixture.github.job_fetch_calls();
    fixture
        .github
        .door
        .half_hello
        .store(true, Ordering::Release);
    fixture.github.door.hang(&[true]);
    let answered = fixture.fetched_within(&job, &sha, SOON).await;
    let opened = fixture.github.door.since(mark);
    answered.context(format!(
        "a TLS handshake that stopped halfway was not given up for a new connection; the connections GitHub was opened: {opened:?}"
    ))?;
    ensure!(
        opened.len() == 2,
        "expected the hung connection and one more, got {opened:?}"
    );
    let deadline = Instant::now() + SLACK;
    while fixture.github.door.given_up.load(Ordering::Acquire) == 0 {
        ensure!(
            Instant::now() < deadline,
            "the hung connection is still open after its `git fetch` was given up"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    served_after_one_fetch(&fixture, &job, &sha, passed).await
}

/// #401: the bound holds for every connection of a `git fetch`, not only its
/// first: when GitHub closes the one that answered and the next hangs while it
/// is set up, that one is given up too, and the refresh starts again.
#[tokio::test]
async fn a_later_connection_of_one_git_fetch_that_hangs_is_replaced_as_well() -> Result<()> {
    let Some(run) = rerun("a_later_connection_of_one_git_fetch_that_hangs_is_replaced_as_well")?
    else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| {
        config
            .with_connect_bound(BOUND)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let (job, mark) = connected(&fixture).await?;
    let passed = fixture.github.job_fetch_calls();
    // Every request of the refresh's `git fetch` needs a connection of its own.
    fixture
        .github
        .door
        .single_use
        .store(true, Ordering::Release);
    fixture.github.door.hang(&[false, true]);
    let answered = fixture.fetched_within(&job, &sha, SOON).await;
    let opened = fixture.github.door.since(mark);
    answered.context(format!(
        "the second connection of a `git fetch` hung and was not replaced; the connections GitHub was opened: {opened:?}"
    ))?;
    let [first, hung, next, ..] = opened.as_slice() else {
        anyhow::bail!("expected an answered, a hung and a new connection, got {opened:?}");
    };
    ensure!(
        !first.hung && hung.hung && opened.iter().filter(|one| one.hung).count() == 1,
        "not the second connection alone that hung: {opened:?}"
    );
    let gap = next.at.duration_since(hung.at);
    ensure!(
        gap + SLACK / 4 >= BOUND && gap <= BOUND + SLACK,
        "the hung connection was given up after {gap:?}, not {BOUND:?}"
    );
    served_after_one_fetch(&fixture, &job, &sha, passed).await
}

/// #401: the ports of this machine whose TCP connect to `port` of 127.0.0.1
/// is not completed yet (`SYN_SENT`).
#[cfg(target_os = "linux")]
fn connecting_to(port: u16) -> Result<Vec<u16>> {
    let remote = format!("0100007F:{port:04X}");
    let mut ports = Vec::new();
    for line in fs::read_to_string("/proc/net/tcp")?.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [_, local, to, "02", ..] = fields.as_slice()
            && *to == remote
            && let Some((_, from)) = local.split_once(':')
        {
            ports.push(u16::from_str_radix(from, 16)?);
        }
    }
    Ok(ports)
}

/// #401: the refresh's TCP connect never completes (GitHub's accept queue is
/// full, so the kernel drops the SYN). It is given up at the bound, and the
/// next connection, which GitHub takes, serves the job from the mirror.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_refresh_whose_connect_never_completes_is_served_on_a_new_connection() -> Result<()> {
    // Longer than the second after which the kernel sends a SYN again: the
    // next connection's first SYN is dropped too.
    const CONNECT_BOUND: Duration = Duration::from_secs(3);
    let Some(run) = rerun("a_refresh_whose_connect_never_completes_is_served_on_a_new_connection")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        config
            .with_connect_bound(CONNECT_BOUND)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let (job, mark) = connected(&fixture).await?;
    let passed = fixture.github.job_fetch_calls();
    let door = &fixture.github.door;
    let address: std::net::SocketAddr = fixture
        .upstream
        .trim_start_matches("https://")
        .parse()
        .context("the stand-in's address")?;

    // Fill the accept queue: a connect that gets no answer shows it is full.
    door.shut.send_replace(true);
    let mut fillers = Vec::new();
    while let Ok(filler) = tokio::time::timeout(
        Duration::from_millis(300),
        tokio::net::TcpStream::connect(address),
    )
    .await
    {
        fillers.push(filler?);
        ensure!(
            fillers.len() <= 2 * BACKLOG as usize,
            "the premise is wrong: the accept queue never fills"
        );
    }
    let filled: Vec<u16> = fillers
        .iter()
        .map(|filler| Ok(filler.local_addr()?.port()))
        .collect::<Result<_>>()?;

    let reopened = async {
        let mut tried: Vec<(u16, Instant)> = Vec::new();
        let deadline = Instant::now() + 3 * CONNECT_BOUND;
        while tried.len() < 2 {
            for from in connecting_to(address.port())? {
                if !tried.iter().any(|(port, _)| *port == from) {
                    tried.push((from, Instant::now()));
                }
            }
            ensure!(
                Instant::now() < deadline,
                "a connect that never completes was not given up for a new one within {:?} of the bound {CONNECT_BOUND:?}; connects tried: {}",
                3 * CONNECT_BOUND,
                tried.len()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // GitHub answers from now on, the second connect included.
        drop(fillers);
        door.shut.send_replace(false);
        Ok(tried[1].1.duration_since(tried[0].1))
    };
    let (_, gap) = tokio::try_join!(fixture.fetched_within(&job, &sha, SOON), reopened)?;
    ensure!(
        gap + SLACK / 4 >= CONNECT_BOUND && gap <= CONNECT_BOUND + SLACK,
        "the connect that never completed was given up after {gap:?}, not {CONNECT_BOUND:?}"
    );
    let opened: Vec<Connection> = door
        .since(mark)
        .into_iter()
        .filter(|connection| !filled.contains(&connection.from))
        .collect();
    ensure!(
        opened.len() == 1,
        "expected one connection after the one that never completed, got {opened:?}"
    );
    served_after_one_fetch(&fixture, &job, &sha, passed).await?;
    says_two_connection_attempts(&captured)
}

/// #401: the bound is on setting a connection up, never on what comes after:
/// once a new connection has replaced one that hung, a transfer on it that
/// keeps moving for far longer than the bound is neither cut nor started
/// again, and the job is served from the mirror.
#[tokio::test]
async fn a_slow_transfer_past_the_connection_bound_is_neither_cut_nor_retried() -> Result<()> {
    let Some(run) = rerun("a_slow_transfer_past_the_connection_bound_is_neither_cut_nor_retried")?
    else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| {
        config
            .with_connect_bound(BOUND)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let (job, mark) = connected(&fixture).await?;
    let passed = fixture.github.job_fetch_calls();
    fixture.github.door.hang(&[true]);
    *lock(&fixture.github.door.trickle) = Some(SLOW_TRANSFER);
    let began = Instant::now();
    let answered = fixture.fetched_within(&job, &sha, SOON).await;
    let opened = fixture.github.door.since(mark);
    let took = answered
        .context(format!(
            "the slow transfer never reached the job; the connections GitHub was opened: {opened:?}"
        ))?
        .duration_since(began);
    ensure!(
        took >= SLOW_TRANSFER,
        "the premise is wrong: the transfer took {took:?}, not {SLOW_TRANSFER:?}"
    );
    ensure!(
        opened.len() == 2,
        "expected the hung connection and the slow one, got {opened:?}"
    );
    served_after_one_fetch(&fixture, &job, &sha, passed).await
}

/// #401: when every connection the refresh makes hangs, the job goes to
/// GitHub at the request limit, as before, not sooner; until then the refresh
/// keeps trying new connections, each given the whole bound.
#[tokio::test]
async fn when_every_connection_hangs_the_job_goes_to_github_at_the_request_limit() -> Result<()> {
    const REQUEST_LIMIT: Duration = Duration::from_secs(6);
    let Some(run) =
        rerun("when_every_connection_hangs_the_job_goes_to_github_at_the_request_limit")?
    else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| {
        config
            .with_connect_bound(BOUND)
            .with_request_refresh_limit(REQUEST_LIMIT)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let (job, mark) = connected(&fixture).await?;
    let passed = fixture.github.job_fetch_calls();
    fixture.github.door.hang_all.store(true, Ordering::Release);
    let began = Instant::now();
    let took = fixture
        .fetched_within(&job, &sha, REQUEST_LIMIT + MARGIN)
        .await?
        .duration_since(began);
    let opened = fixture.github.door.since(mark);
    fixture
        .checked_out(&job, &fixture.widgets.bare, &sha)
        .await?;
    ensure!(
        took >= REQUEST_LIMIT,
        "the job went to GitHub after {took:?}, before the {REQUEST_LIMIT:?} limit; the connections: {opened:?}"
    );
    ensure!(
        fixture.github.job_fetch_calls() == passed + 1,
        "the job's fetch was not passed to GitHub once"
    );
    ensure!(
        opened.len() >= 3 && opened.iter().all(|connection| connection.hung),
        "within the {REQUEST_LIMIT:?} limit the refresh did not try several connections, each hung: {opened:?}"
    );
    for pair in opened.windows(2) {
        let gap = pair[1].at.duration_since(pair[0].at);
        ensure!(
            gap + SLACK / 4 >= BOUND,
            "a connection was given up after {gap:?}, before the bound {BOUND:?}"
        );
    }
    Ok(())
}

/// #401: a job's `GET info/refs` of `acme/widgets`, sent through the cache as
/// git starts a fetch with it; the status it got, within [`SOON`].
async fn info_refs(fixture: &Fixture) -> Result<u16> {
    let ca = fs::read(fixture.root.join("ca.pem"))?;
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::https(format!(
            "http://{}",
            fixture.cache.listen_addr()
        ))?)
        .tls_certs_only([reqwest::Certificate::from_pem(&ca)?])
        .timeout(SOON)
        .build()?;
    let response = client
        .get(format!(
            "https://github.com/{OWNER}/{WIDGETS}/info/refs?service=git-upload-pack"
        ))
        .header("git-protocol", "version=2")
        .header("user-agent", JOB_AGENT)
        .header("authorization", format!("basic {}", credential(ADMIN)))
        .send()
        .await
        .context(format!(
            "the job's info/refs got no answer; the connections GitHub was opened: {:?}",
            fixture.github.door.since(0)
        ))?;
    Ok(response.status().as_u16())
}

/// #401: a fetch of `sha` with `arguments` sent through the cache as a job's,
/// answered within [`SOON`].
async fn job_request_soon(fixture: &Fixture, arguments: &[String]) -> Result<(u16, Vec<u8>)> {
    tokio::time::timeout(SOON, fixture.job_request(ADMIN, WIDGETS, arguments))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "a job's fetch got no answer within {SOON:?}; the connections GitHub was opened: {:?}",
                fixture.github.door.since(0)
            )
        })?
}

/// #401: the proxy's authorization check and an `info/refs` it passes on are
/// asked on a new connection when theirs hangs: the check's yes lets the
/// mirror serve the job, which otherwise goes to GitHub, and the `info/refs`
/// gets GitHub's answer.
#[tokio::test]
async fn an_authorization_check_and_an_info_refs_whose_connection_hangs_are_asked_on_a_new_one()
-> Result<()> {
    let Some(run) = rerun(
        "an_authorization_check_and_an_info_refs_whose_connection_hangs_are_asked_on_a_new_one",
    )?
    else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| config.with_connect_bound(BOUND)).await?;
    let sha = fixture.commits[1].clone();
    // Every request makes a connection of its own, so each can hang.
    fixture
        .github
        .door
        .single_use
        .store(true, Ordering::Release);
    fixture.github.door.hang(&[true]);
    let (status, body) = job_request_soon(&fixture, &fetch_arguments(&sha, &["deepen 1"])).await?;
    ensure!(
        status == 200 && pack_objects(&body).is_some(),
        "the job's fetch got {status} and no pack"
    );
    ensure!(
        fixture.github.job_requests("/info/refs") == 1 && fixture.github.job_fetch_calls() == 0,
        "expected one authorization check and the mirror's answer; GitHub got {} check(s) and {} of the job's fetches",
        fixture.github.job_requests("/info/refs"),
        fixture.github.job_fetch_calls()
    );

    fixture.github.door.hang(&[true]);
    let status = info_refs(&fixture).await?;
    ensure!(status == 200, "the job's info/refs got {status}, not 200");
    ensure!(
        fixture.github.job_requests("/info/refs") == 2,
        "the info/refs reached GitHub {} times, not once",
        fixture.github.job_requests("/info/refs") - 1
    );
    Ok(())
}

/// #401: only a connection that was not set up is tried again. A request
/// GitHub got is never sent twice for it: not one whose connection then
/// closed with no answer (the job gets a 502), nor one GitHub takes longer
/// than the bound to answer. Each is first sent on the second connection,
/// after the first hung.
#[tokio::test]
async fn a_request_github_got_is_not_sent_again_by_the_connection_retry() -> Result<()> {
    let Some(run) = rerun("a_request_github_got_is_not_sent_again_by_the_connection_retry")? else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| {
        config
            .with_connect_bound(BOUND)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let door = &fixture.github.door;
    door.hang(&[true]);
    door.drop_next.store(true, Ordering::Release);
    let status = info_refs(&fixture).await?;
    let got = lock(&fixture.github.seen).len();
    ensure!(
        status == 502 && got == 1 && door.count() == 2,
        "an info/refs whose connection closed unanswered: status {status}, not 502; GitHub got it {got} time(s), not once; connections: {:?}",
        door.since(0)
    );

    // A fetch the cache does not know goes to GitHub at once, on a new
    // connection: the last one is closed.
    let sha = fixture.commits[1].clone();
    let mark = door.count();
    door.hang(&[true]);
    *lock(&fixture.github.slow) = Some(sha.clone());
    let arguments = fetch_arguments(&sha, &[UNKNOWN_ARGUMENT]);
    let answer = job_request_soon(&fixture, &arguments).await?;
    let got = fixture.github.job_fetch_calls();
    let opened = door.since(mark);
    let direct = fixture
        .direct_request(ADMIN, WIDGETS, fetch_body(&arguments))
        .await?;
    same_answer("the slow answer", &answer, &direct)?;
    ensure!(
        got == 1 && opened.len() == 2,
        "a fetch GitHub took 2 s over: GitHub got it {got} time(s), not once; connections: {opened:?}"
    );
    Ok(())
}

/// #401: a request whose body the cache passes on as it comes, a push, keeps
/// the whole of it when its connection hangs: GitHub gets it once, complete, on
/// the next connection, and the job gets GitHub's answer.
#[tokio::test]
async fn a_push_whose_connection_hangs_reaches_github_whole_and_once() -> Result<()> {
    let Some(run) = rerun("a_push_whose_connection_hangs_reaches_github_whole_and_once")? else {
        return Ok(());
    };
    let fixture = fixture_with(run, |config| config.with_connect_bound(BOUND)).await?;
    let ca = fs::read(fixture.root.join("ca.pem"))?;
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::https(format!(
            "http://{}",
            fixture.cache.listen_addr()
        ))?)
        .tls_certs_only([reqwest::Certificate::from_pem(&ca)?])
        .timeout(SOON)
        .build()?;
    // Far more than a socket holds, and not the same all through.
    let pushed: Vec<u8> = (0..=250_u8).cycle().take(1 << 20).collect();
    let push = |client: &reqwest::Client, host: &str| {
        client
            .post(format!("{host}/{OWNER}/{WIDGETS}/git-receive-pack"))
            .header("content-type", "application/x-git-receive-pack-request")
            .header("user-agent", JOB_AGENT)
            .header("authorization", format!("basic {}", credential(ADMIN)))
            .body(pushed.clone())
            .send()
    };
    fixture.github.door.hang(&[true]);
    let response = push(&client, "https://github.com").await.context(format!(
        "the push got no answer; the connections GitHub was opened: {:?}",
        fixture.github.door.since(0)
    ))?;
    let status = response.status().as_u16();
    let got: Vec<Vec<u8>> = lock(&fixture.github.seen)
        .iter()
        .filter(|seen| seen.path.ends_with("/git-receive-pack"))
        .map(|seen| seen.body.clone())
        .collect();
    let opened = fixture.github.door.since(0);
    ensure!(
        got.len() == 1 && opened.len() == 2,
        "the push reached GitHub {} time(s), not once; status {status}; connections: {opened:?}",
        got.len()
    );
    ensure!(
        got[0] == pushed,
        "GitHub got {} byte(s) of the push's {}, or other ones",
        got[0].len(),
        pushed.len()
    );
    // #404: the same push sent to GitHub itself, no cache in the way.
    let ca = fs::read(fixture.run.dir.join("github-ca.pem"))?;
    let straight = reqwest::Client::builder()
        .no_proxy()
        .tls_certs_only([reqwest::Certificate::from_pem(&ca)?])
        .timeout(STEP)
        .build()?;
    let direct = push(&straight, &fixture.upstream).await?.status().as_u16();
    ensure!(
        status == direct && status != 502,
        "the job got {status}, not GitHub's answer to the push, {direct}"
    );
    Ok(())
}

/// #401: a warm-up whose connections hang, for the App's token, for each of
/// the listing's two requests and for its `git fetch`, gets each on a new
/// one: it fetches the new commit into the mirror and does not fail.
#[tokio::test]
async fn a_warm_up_whose_connections_hang_gets_its_token_listing_and_commit_on_new_ones()
-> Result<()> {
    // Long enough that the job is done before the first warm-up.
    const INTERVAL: Duration = Duration::from_secs(4);
    let Some(run) =
        rerun("a_warm_up_whose_connections_hang_gets_its_token_listing_and_commit_on_new_ones")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = app_fixture(run, |config| {
        config
            .with_connect_bound(BOUND)
            .with_retry_waits(QUICK_RETRIES.to_vec())
            .with_warm_interval(INTERVAL)
    })
    .await?;
    let door = &fixture.github.door;
    // Every request makes a connection of its own, so each can hang.
    door.single_use.store(true, Ordering::Release);
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture
        .fetched(&job, &fixture.commits[1].clone(), false)
        .await?;
    let sha = commit(&fixture.run, &fixture.widgets, "two").await?;
    let mark = door.count();
    door.hang(&[true, false, true, false, true, false, true]);
    ensure!(
        lock(&fixture.github.app()?.attempts).is_empty(),
        "the premise is wrong: a warm-up began before its connections could hang"
    );
    let warmed = fixture
        .until_mirror_has(&sha, SOON, "the warm-up did not fetch the new commit")
        .await;
    let opened = door.since(mark);
    warmed.context(format!(
        "{}; the connections GitHub was opened: {opened:?}",
        fixture.github.app_report()
    ))?;
    ensure!(
        opened.iter().filter(|connection| connection.hung).count() == 4,
        "the premise is wrong: not four connections hung: {opened:?}"
    );
    let failed = captured.logged(|line| line.contains("warming") && line.contains("failed"));
    ensure!(
        failed.is_empty() && fixture.github.mints() == 1,
        "the warm-up failed instead of trying a new connection ({} token(s) minted): {failed:?}",
        fixture.github.mints()
    );
    Ok(())
}

/// #401: a proxy that takes `CONNECT` only, as a host's `HTTPS_PROXY`,
/// listening on `address`; counts the tunnels it opened.
async fn host_proxy(address: &str) -> Result<Arc<Mutex<usize>>> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    let tunnels = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&tunnels);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let counted = Arc::clone(&counted);
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(client.read_u8().await?);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let target = head
                    .strip_prefix("CONNECT ")
                    .and_then(|rest| rest.split_whitespace().next())
                    .context("not a CONNECT")?;
                let mut upstream = tokio::net::TcpStream::connect(target).await?;
                *lock(&counted) += 1;
                client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
                tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
                Ok::<_, anyhow::Error>(())
            });
        }
    });
    Ok(tunnels)
}

/// #401: on a host that reaches GitHub through the proxy its `HTTPS_PROXY`
/// names, every connection of the cache still goes through that proxy, and a
/// refresh whose connection hangs behind it is served on a new one.
#[tokio::test]
async fn a_hosts_proxy_variable_still_applies_and_a_hung_connection_through_it_is_replaced()
-> Result<()> {
    const PROXY: &str = "HTTPS_PROXY";
    // The variable must be set before the test's process starts, so its port
    // is picked here and listened on there.
    let free = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let Some(run) = rerun_with(
        "a_hosts_proxy_variable_still_applies_and_a_hung_connection_through_it_is_replaced",
        &[(PROXY, format!("http://{free}"))],
    )?
    else {
        return Ok(());
    };
    let proxy = std::env::var(PROXY)?;
    let tunnels = host_proxy(proxy.trim_start_matches("http://")).await?;
    let fixture = fixture_with(run, |config| {
        config
            .with_connect_bound(BOUND)
            .with_retry_waits(QUICK_RETRIES.to_vec())
    })
    .await?;
    let sha = fixture.commits[1].clone();
    let (job, mark) = connected(&fixture).await?;
    ensure!(
        *lock(&tunnels) == mark && mark > 0,
        "the premise is wrong: {} of the cache's {mark} connections went through the host's proxy",
        *lock(&tunnels)
    );
    let passed = fixture.github.job_fetch_calls();
    fixture.github.door.hang(&[true]);
    let answered = fixture.fetched_within(&job, &sha, SOON).await;
    let opened = fixture.github.door.since(mark);
    answered.context(format!(
        "a connection that hung behind the host's proxy was not replaced; the connections GitHub was opened: {opened:?}"
    ))?;
    ensure!(
        opened.len() == 2 && *lock(&tunnels) == mark + 2,
        "expected the hung connection and one more, both through the host's proxy; GitHub was opened {opened:?}, the proxy {} more",
        *lock(&tunnels) - mark
    );
    served_after_one_fetch(&fixture, &job, &sha, passed).await
}

/// `config` with `amount` bytes for the checks' copies, under `memory`, on a
/// machine with plenty available.
fn in_memory(config: git_cache::Config, memory: &Path, amount: u64) -> git_cache::Config {
    config
        .with_check_memory(amount)
        .with_check_memory_dir(memory.to_path_buf())
        .with_available_memory(|| Some(PLENTY))
}

/// Where a check read its pack into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Copied {
    Memory,
    /// Beside the mirror.
    Disk,
}

/// Commits `bytes` that no compression shrinks to `repository` and pushes
/// them; answers the commit. `seed`: other bytes for another repository.
async fn grow(run: &Run, repository: &Repository, seed: u64, bytes: u64) -> Result<String> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let noise: Vec<u8> = (0..bytes / 8)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        })
        .collect();
    fs::write(repository.work.join("noise.bin"), noise)?;
    commit(run, repository, "noise").await
}

/// The memory the files under `memory` take, in whole pages as the kernel
/// counts it, a file with several names once.
fn held(memory: &Path) -> Result<u64> {
    let mut counted = HashSet::new();
    Ok(walk(memory)?
        .0
        .iter()
        .filter_map(|file| fs::metadata(file).ok())
        .filter(|metadata| counted.insert((metadata.dev(), metadata.ino())))
        .map(|metadata| metadata.blocks() * 512)
        .sum())
}

/// #488: git gives a finished pack its final name before it takes the
/// temporary one away, and a pack under both names is held once.
#[test]
fn a_file_with_two_names_is_held_once() -> Result<()> {
    let memory = tempfile::Builder::new()
        .prefix("gridops-git-cache-held-")
        .tempdir()?;
    let pack = memory.path().join("tmp_pack");
    fs::write(&pack, vec![1; 64 * 1024])?;
    let one_name = held(memory.path())?;
    ensure!(one_name > 0, "the file takes no memory");
    fs::hard_link(&pack, memory.path().join("pack-final.pack"))?;
    let two_names = held(memory.path())?;
    ensure!(
        two_names == one_name,
        "{one_name} bytes under two names were counted as {two_names}"
    );
    memory.close()?;
    Ok(())
}

/// The repositories under `memory`: the copies the cache keeps there.
fn copies(memory: &Path) -> Result<Vec<PathBuf>> {
    Ok(walk(memory)?
        .1
        .iter()
        .filter(|directory| directory.file_name().is_some_and(|name| name == "objects"))
        .filter_map(|objects| objects.parent().map(Path::to_path_buf))
        .collect())
}

/// Watches the memory the cache holds, every millisecond, from a thread of
/// its own, until it is asked what it saw.
struct Watch {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Result<Watched>>,
}

/// What a [`Watch`] saw.
#[derive(Debug, Default)]
struct Watched {
    /// The most memory held at once.
    most: u64,
    /// A copy was in memory while one was beside a mirror.
    both: bool,
}

impl Watch {
    fn start(memory: &Path, root: &Path) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, memory, owner) = (
            Arc::clone(&stop),
            memory.to_path_buf(),
            root.join("mirrors").join("github.com").join(OWNER),
        );
        let thread = std::thread::spawn(move || {
            let mut watched = Watched::default();
            while !stopped.load(Ordering::Acquire) {
                // The disk first: a copy there means the memory was freed
                // before this moment.
                let on_disk = !beside(&owner)?.is_empty();
                watched.both |= on_disk && !copies(&memory)?.is_empty();
                watched.most = watched.most.max(held(&memory)?);
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(watched)
        });
        Self { stop, thread }
    }

    fn saw(self) -> Result<Watched> {
        self.stop.store(true, Ordering::Release);
        self.thread
            .join()
            .map_err(|_| anyhow::anyhow!("the thread watching the memory panicked"))?
    }
}

/// The checks' scratch repositories beside the mirrors of `owner`, a folder
/// that may not be there yet.
fn beside(owner: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(owner) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".verifying-")
        })
        .map(|entry| entry.path())
        .collect())
}

impl Fixture {
    /// Where each check the cache began after its first `mark` git calls
    /// put its copy, in order.
    fn copies_since(&self, mark: usize, memory: &Path) -> Result<Vec<Copied>> {
        let mirrors = self.root.join("mirrors");
        self.calls()
            .into_iter()
            .skip(mark)
            .filter(|call| call.split_whitespace().any(|word| word == "index-pack"))
            .map(|call| {
                if call.contains(&*memory.to_string_lossy()) {
                    Ok(Copied::Memory)
                } else if call.contains(&*mirrors.to_string_lossy()) {
                    Ok(Copied::Disk)
                } else {
                    Err(anyhow::anyhow!(
                        "a check's copy is neither under {} nor beside its mirror: `git {call}`",
                        memory.display()
                    ))
                }
            })
            .collect()
    }

    /// A job's full fetch of `acme/<repo>`, started; it runs on its own.
    async fn start_full(&self, repo: &str) -> Result<(PathBuf, tokio::process::Child)> {
        let dir = self.client(ADMIN, repo).await?;
        let mut args = vec!["-c", "protocol.version=2", "fetch"];
        args.extend(FULL);
        let child = self
            .runner_git(&dir, &args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        Ok((dir, child))
    }

    /// A job's full fetch of `acme/<repo>`, whose mirror has to be checked
    /// for it: it must succeed within [`SOON`]. Answers the checkout and
    /// where the checks run for it put their copies.
    async fn checked(&self, repo: &str, memory: &Path) -> Result<(PathBuf, Vec<Copied>)> {
        let mark = self.calls().len();
        let (dir, job) = self.start_full(repo).await?;
        finished(job).await?;
        Ok((dir, self.copies_since(mark, memory)?))
    }

    /// Waits, at most [`SOON`], for `count` checks' `pack-objects` among the
    /// calls the cache made after its first `mark`, which [`HOLD`] keeps
    /// from making a pack: each check has its scratch repository by then.
    async fn until_checking(&self, mark: usize, count: usize) -> Result<()> {
        let deadline = Instant::now() + SOON;
        while self
            .pack_making_since(mark)
            .iter()
            .filter(|call| call.contains(" pack-objects "))
            .count()
            < count
        {
            ensure!(
                Instant::now() < deadline,
                "{count} check(s) of a mirror did not start within {SOON:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    /// The next pack the cache makes to check a mirror leaves out `commit`
    /// and all it reaches, though the mirror holds it: real `git
    /// pack-objects`, successful, its pack incomplete, as with the stale
    /// bitmap of #315. Only that one pack.
    fn cut_the_next_pack(&self, commit: &str) -> Result<()> {
        fs::write(self.run.dir.join(CUT), format!("^{commit}\n"))?;
        Ok(())
    }

    /// The next `git index-pack` the cache runs to check a mirror fails part
    /// way through writing the pack, as in a full file system: real git, its
    /// writes refused by the kernel past a file size limit. Only that one.
    fn fail_the_next_copys_writes(&self) -> Result<()> {
        fs::write(self.run.dir.join(UNWRITABLE), "")?;
        Ok(())
    }
}

/// Waits, at most [`SOON`], for a job's `git`, which must succeed.
async fn finished(job: tokio::process::Child) -> Result<()> {
    let output = tokio::time::timeout(SOON, job.wait_with_output())
        .await
        .context(format!("a job's full fetch got no answer within {SOON:?}"))??;
    ensure!(
        output.status.success(),
        "a job's full fetch failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Waits, at most [`SOON`], until no copy is left under `memory`.
async fn until_freed(memory: &Path) -> Result<()> {
    let deadline = Instant::now() + SOON;
    loop {
        let left = copies(memory)?;
        if left.is_empty() {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "after {SOON:?} the memory still holds {left:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The log lines of a check that failed, of a rebuild, or of a fetch sent to
/// GitHub: none may come of a check that ran out of memory.
fn troubles(captured: &Captured) -> Vec<String> {
    captured.logged(|line| {
        (line.contains("verifying") && line.contains("failed"))
            || line.contains("rebuilding the mirror")
            || line.contains("passed a fetch")
    })
}

/// #406 test 1: with an amount set, a whole mirror is checked in memory. While
/// the check runs, its copy is under the memory directory, behind a
/// directory only the agent's user can enter, and nothing is beside the
/// mirror. The job is served from the mirror, and the memory is freed.
#[tokio::test]
async fn a_whole_mirror_is_checked_in_memory_with_nothing_beside_it() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("a_whole_mirror_is_checked_in_memory_with_nothing_beside_it")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| in_memory(config, &memory, 8 * MIB)).await?;
    history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;

    fixture.hold_pack_making()?;
    let mark = fixture.calls().len();
    let (dir, job) = fixture.start_full(WIDGETS).await?;
    fixture.until_checking(mark, 1).await?;
    let owner = fixture.root.join("mirrors").join("github.com").join(OWNER);
    let (on_disk, in_memory) = (beside(&owner)?, copies(&memory)?);
    ensure!(
        on_disk.is_empty() && in_memory.len() == 1,
        "a check with 8 MiB of memory set has its copy beside the mirror ({on_disk:?}), not in memory ({in_memory:?})"
    );
    let private = in_memory[0]
        .ancestors()
        .take_while(|directory| directory.starts_with(&memory))
        .any(|directory| {
            fs::metadata(directory).is_ok_and(|found| found.permissions().mode() & 0o777 == 0o700)
        });
    ensure!(
        private,
        "other users can enter every directory from {} down to the copy {}",
        memory.display(),
        in_memory[0].display()
    );
    fixture.release_pack_making()?;

    finished(job).await?;
    fixture.same_result(&dir, &direct).await?;
    let copied = fixture.copies_since(mark, &memory)?;
    ensure!(
        copied == [Copied::Memory],
        "the mirror's one check put its copies: {copied:?}"
    );
    let troubles = troubles(&captured);
    ensure!(
        troubles.is_empty(),
        "the check in memory failed: {troubles:?}"
    );
    fixture.until_verified_recorded().await?;
    until_freed(&memory).await
}

/// #406 test 2, the failure of #315: the mirror is whole, but the pack `git
/// pack-objects` makes of it lacks history. The check in memory fails, with
/// no second try on disk (whose pack would be whole, and pass), so the job
/// gets GitHub's answer and the mirror is rebuilt.
#[tokio::test]
async fn an_incomplete_pack_from_a_whole_mirror_fails_the_check_in_memory() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("an_incomplete_pack_from_a_whole_mirror_fails_the_check_in_memory")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| in_memory(config, &memory, 8 * MIB)).await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let mirror = fixture.plant_mirror(&fixture.tips().await?).await?;
    run_git(
        &fixture.run,
        &mirror,
        &["fsck", "--connectivity-only", "--no-dangling"],
    )
    .await
    .context("the premise is wrong: the planted mirror is not whole")?;

    let mark = fixture.calls().len();
    fixture.cut_the_next_pack(&history.main[1])?;
    fixture
        .passed_through_then_rebuilt(&captured, &FULL, &direct, None)
        .await?;
    // The mirror's check, then the rebuilt one's.
    let copied = fixture.copies_since(mark, &memory)?;
    ensure!(
        copied == [Copied::Memory, Copied::Memory],
        "the failed check and the rebuilt mirror's put their copies: {copied:?}"
    );
    until_freed(&memory).await
}

/// #406 test 3: a mirror larger than the amount is checked on disk at once,
/// with no try in memory, and passes; one that fits is checked in memory by
/// the same agent.
#[tokio::test]
async fn a_mirror_larger_than_the_amount_is_checked_on_disk() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("a_mirror_larger_than_the_amount_is_checked_on_disk")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| in_memory(config, &memory, MIB)).await?;
    grow(&fixture.run, &fixture.widgets, 1, 3 * MIB).await?;

    let (_, small) = fixture.checked(SECRET, &memory).await?;
    let (dir, large) = fixture.checked(WIDGETS, &memory).await?;
    ensure!(
        small == [Copied::Memory] && large == [Copied::Disk],
        "with 1 MiB of memory set, a mirror of a few KiB was checked in {small:?} and one of 3 MiB in {large:?}"
    );
    fixture
        .same_result(&dir, &fixture.direct(&FULL).await?)
        .await?;
    let troubles = troubles(&captured);
    ensure!(troubles.is_empty(), "a check failed: {troubles:?}");
    Ok(())
}

/// #406 test 4: the copy outgrows the amount part way, because the check took
/// it to need less than it does. The check frees the memory, runs again on
/// disk and passes: the job is served from the mirror, whole, with no
/// failed check, no rebuild and nothing passed to GitHub. The memory held
/// never passes the amount.
#[tokio::test]
async fn a_check_that_runs_out_of_memory_part_way_runs_again_on_disk() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("a_check_that_runs_out_of_memory_part_way_runs_again_on_disk")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| {
        in_memory(config, &memory, MIB).with_check_memory_estimate(MIB / 2)
    })
    .await?;
    grow(&fixture.run, &fixture.widgets, 1, 3 * MIB).await?;

    let watch = Watch::start(&memory, &fixture.root);
    let (dir, copied) = fixture.checked(WIDGETS, &memory).await?;
    let watched = watch.saw()?;
    ensure!(
        copied == [Copied::Memory, Copied::Disk],
        "a check whose copy outgrows its memory did not begin in memory and run again on disk: {copied:?}"
    );
    ensure!(
        watched.most <= MIB,
        "the check held {} bytes of memory, more than the {MIB} set",
        watched.most
    );
    ensure!(
        !watched.both,
        "the check on disk began before the copy in memory was gone"
    );
    let troubles = troubles(&captured);
    ensure!(
        troubles.is_empty(),
        "running out of memory was taken for a broken mirror: {troubles:?}"
    );
    fixture
        .same_result(&dir, &fixture.direct(&FULL).await?)
        .await?;
    fixture.until_verified_recorded().await?;
    until_freed(&memory).await
}

/// #406: memory can run out with room left of the amount, as when other
/// programs fill the tmpfs. Then `git` fails to write the copy. That says
/// nothing of the mirror: the check runs again on disk and passes, the job is
/// served, and nothing is rebuilt.
#[tokio::test]
async fn a_check_whose_copy_cannot_be_written_in_memory_runs_again_on_disk() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("a_check_whose_copy_cannot_be_written_in_memory_runs_again_on_disk")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| in_memory(config, &memory, 8 * MIB)).await?;
    grow(&fixture.run, &fixture.widgets, 1, MIB / 4).await?;

    fixture.fail_the_next_copys_writes()?;
    let (dir, copied) = fixture.checked(WIDGETS, &memory).await?;
    ensure!(
        copied == [Copied::Memory, Copied::Disk],
        "a check that could not write its copy in memory did not run again on disk: {copied:?}"
    );
    let troubles = troubles(&captured);
    ensure!(
        troubles.is_empty(),
        "a copy that could not be written was taken for a broken mirror: {troubles:?}"
    );
    fixture
        .same_result(&dir, &fixture.direct(&FULL).await?)
        .await?;
    fixture.until_verified_recorded().await?;
    until_freed(&memory).await
}

/// #406 test 5: the amount set is no proof that the memory is free. While the
/// machine has barely more available than the copy takes, or its available
/// memory cannot be read, a check runs on disk; once there is plenty, the
/// next runs in memory.
#[tokio::test]
async fn a_machine_short_of_available_memory_checks_on_disk() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("a_machine_short_of_available_memory_checks_on_disk")?
    else {
        return Ok(());
    };
    let available = Arc::new(Mutex::new(None));
    let read = Arc::clone(&available);
    let fixture = fixture_with(run, |config| {
        in_memory(config, &memory, 8 * MIB).with_available_memory(move || *lock(&read))
    })
    .await?;
    grow(&fixture.run, &fixture.widgets, 1, 2 * MIB).await?;

    for (reading, expected) in [
        (Some(2 * MIB + MIB / 2), Copied::Disk),
        (None, Copied::Disk),
        (Some(PLENTY), Copied::Memory),
    ] {
        *lock(&available) = reading;
        // A new commit, so the mirror has to be checked again.
        commit(&fixture.run, &fixture.widgets, &format!("{reading:?}")).await?;
        let (_, copied) = fixture.checked(WIDGETS, &memory).await?;
        ensure!(
            copied == [expected],
            "with {reading:?} bytes available, a check of a 2 MiB mirror put its copy in {copied:?}, not {expected:?}"
        );
    }
    Ok(())
}

/// #406 test 6: two mirrors checked at once share the one amount. It holds
/// either's copy but not both, so one check runs in memory and the other
/// goes to disk at once instead of waiting for room; together they never
/// hold more than the amount, and both jobs are served.
#[tokio::test]
async fn two_checks_at_once_never_hold_more_memory_than_the_amount() -> Result<()> {
    const AMOUNT: u64 = 7 * MIB / 2;
    let Some((run, memory)) =
        rerun_with_tmpfs("two_checks_at_once_never_hold_more_memory_than_the_amount")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with(run, |config| in_memory(config, &memory, AMOUNT)).await?;
    grow(&fixture.run, &fixture.widgets, 1, 2 * MIB).await?;
    grow(&fixture.run, &fixture.secret_repository, 2, 2 * MIB).await?;

    let watch = Watch::start(&memory, &fixture.root);
    fixture.hold_pack_making()?;
    let mark = fixture.calls().len();
    let (_, first) = fixture.start_full(WIDGETS).await?;
    let (_, second) = fixture.start_full(SECRET).await?;
    // Both are under way at once: neither waits for the other's memory.
    fixture.until_checking(mark, 2).await?;
    fixture.release_pack_making()?;
    finished(first).await?;
    finished(second).await?;
    let watched = watch.saw()?;
    let copied = fixture.copies_since(mark, &memory)?;
    ensure!(
        copied.len() == 2 && copied.contains(&Copied::Memory) && copied.contains(&Copied::Disk),
        "two checks at once, with memory for one, put their copies: {copied:?}"
    );
    ensure!(
        watched.most <= AMOUNT,
        "together the checks held {} bytes of memory, more than the {AMOUNT} set",
        watched.most
    );
    let troubles = troubles(&captured);
    ensure!(troubles.is_empty(), "a check failed: {troubles:?}");
    until_freed(&memory).await
}

/// #406 test 7: a copy an agent killed during a check left in memory is
/// removed when the agent starts again, and nothing else in the directory
/// is. The leftover is a real one: a running check's, put back after it.
#[tokio::test]
async fn a_copy_a_killed_agent_left_in_memory_is_removed_at_start() -> Result<()> {
    leftover_removed_by_a_restart(
        "a_copy_a_killed_agent_left_in_memory_is_removed_at_start",
        8 * MIB,
    )
    .await
}

/// #406: it is removed too when the amount was set to 0 before that start, so
/// an operator who turns the check in memory off is left with no copy.
#[tokio::test]
async fn a_copy_a_killed_agent_left_in_memory_is_removed_with_the_amount_at_0() -> Result<()> {
    leftover_removed_by_a_restart(
        "a_copy_a_killed_agent_left_in_memory_is_removed_with_the_amount_at_0",
        0,
    )
    .await
}

/// `test`: with 8 MiB set, a check's copy is put back after it as a killed
/// agent leaves it, and the agent restarted with `amount`.
async fn leftover_removed_by_a_restart(test: &str, amount: u64) -> Result<()> {
    let Some((run, memory)) = rerun_with_tmpfs(test)? else {
        return Ok(());
    };
    let mut fixture = fixture_with(run, |config| in_memory(config, &memory, 8 * MIB)).await?;
    let copy_tree = |from: &Path, to: &Path| {
        let mut command = Command::new("cp");
        command.arg("-a").arg(from.join(".")).arg(to);
        succeed(command)
    };

    fixture.hold_pack_making()?;
    let mark = fixture.calls().len();
    let (_, job) = fixture.start_full(WIDGETS).await?;
    fixture.until_checking(mark, 1).await?;
    ensure!(
        !copies(&memory)?.is_empty(),
        "the check has no copy in memory, so a killed agent would leave none"
    );
    let kept = fixture.run.dir.join("left-in-memory");
    fs::create_dir(&kept)?;
    copy_tree(&memory, &kept).await?;
    fixture.release_pack_making()?;
    finished(job).await?;
    until_freed(&memory).await?;

    copy_tree(&kept, &memory).await?;
    ensure!(
        !copies(&memory)?.is_empty(),
        "the premise is wrong: no leftover was put back"
    );
    let other = memory.join("not-the-caches");
    fs::create_dir(&other)?;
    fs::write(other.join("file"), "another program's\n")?;
    fixture
        .restart_with(|config| in_memory(config, &memory, amount))
        .await?;
    until_freed(&memory)
        .await
        .context("the restarted agent kept the copy a killed one left")?;
    ensure!(
        other.join("file").is_file(),
        "the restarted agent removed a file that is not the cache's"
    );
    Ok(())
}

/// #406: a check cancelled while its copy is in memory (its future dropped,
/// as when the agent stops) frees the memory itself.
#[test]
fn a_check_cancelled_part_way_leaves_nothing_in_memory() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("a_check_cancelled_part_way_leaves_nothing_in_memory")?
    else {
        return Ok(());
    };
    let agent = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let began = agent.block_on(async {
        let fixture = fixture_with(run, |config| in_memory(config, &memory, 8 * MIB)).await?;
        fixture.hold_pack_making()?;
        let mark = fixture.calls().len();
        let (_, job) = fixture.start_full(WIDGETS).await?;
        fixture.until_checking(mark, 1).await?;
        drop(job);
        copies(&memory)
    })?;
    ensure!(
        !began.is_empty(),
        "the check has no copy in memory, so there is nothing to free"
    );
    // Drops every task of the cache, the check among them.
    drop(agent);
    let left = copies(&memory)?;
    ensure!(left.is_empty(), "the cancelled check left {left:?}");
    Ok(())
}

/// #406 test 8: with no amount, or 0, the copy goes beside the mirror as
/// before and the memory directory is not used; the same mirror is checked
/// in memory while an amount is set.
#[tokio::test]
async fn without_an_amount_the_check_runs_on_disk_as_before() -> Result<()> {
    let Some((run, memory)) =
        rerun_with_tmpfs("without_an_amount_the_check_runs_on_disk_as_before")?
    else {
        return Ok(());
    };
    let mut fixture = fixture_with(run, |config| in_memory(config, &memory, 8 * MIB)).await?;
    let (_, set) = fixture.checked(WIDGETS, &memory).await?;
    ensure!(
        set == [Copied::Memory],
        "with an amount set, a check put its copy in {set:?}"
    );

    fixture
        .restart_with(|config| in_memory(config, &memory, 0))
        .await?;
    commit(&fixture.run, &fixture.widgets, "zero set").await?;
    let (_, zero) = fixture.checked(WIDGETS, &memory).await?;
    fixture
        .restart_with(|config| {
            config
                .with_check_memory_dir(memory.clone())
                .with_available_memory(|| Some(PLENTY))
        })
        .await?;
    commit(&fixture.run, &fixture.widgets, "none set").await?;
    let (_, unset) = fixture.checked(WIDGETS, &memory).await?;
    ensure!(
        zero == [Copied::Disk] && unset == [Copied::Disk],
        "with 0 set, a check put its copy in {zero:?}; with no amount, in {unset:?}"
    );
    Ok(())
}

/// #406: a directory that is not on a memory file system is never used for a
/// copy, whatever the amount: the check runs beside the mirror as before.
#[tokio::test]
async fn a_directory_that_is_not_on_a_memory_file_system_is_not_used() -> Result<()> {
    const TEST: &str = "a_directory_that_is_not_on_a_memory_file_system_is_not_used";
    let Some((run, memory)) = rerun_with_tmpfs(TEST)? else {
        return Ok(());
    };
    // Not the temporary directory, which may be a tmpfs itself.
    let disk = tempfile::Builder::new()
        .prefix("gridops-git-cache-disk-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    ensure!(
        !on_tmpfs(disk.path()),
        "{TEST} needs a directory on disk, and cargo's target directory is on a tmpfs"
    );
    let mut fixture = fixture_with(run, |config| in_memory(config, &memory, 8 * MIB)).await?;
    let (_, copied) = fixture.checked(WIDGETS, &memory).await?;
    ensure!(
        copied == [Copied::Memory],
        "with a directory on a tmpfs, a check put its copy in {copied:?}"
    );

    fixture
        .restart_with(|config| in_memory(config, disk.path(), 8 * MIB))
        .await?;
    commit(&fixture.run, &fixture.widgets, "on disk").await?;
    let (_, copied) = fixture.checked(WIDGETS, disk.path()).await?;
    ensure!(
        copied == [Copied::Disk],
        "a check put its copy in a directory that is not on a memory file system"
    );
    Ok(())
}

/// #406: `docs/fleet-agent.md`'s settings table has a row for the amount,
/// with its default, off.
#[test]
fn the_check_memory_setting_is_documented_with_its_default() -> Result<()> {
    const DOC: &str = include_str!("../../../docs/fleet-agent.md");
    let name = "GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB";
    let row = DOC
        .lines()
        .find(|line| line.starts_with(&format!("| `{name}` |")));
    ensure!(
        row.is_some_and(|row| row.contains("default 0") || row.contains("default `0`")),
        "docs/fleet-agent.md's settings table has no row for {name} with \"default 0\": {row:?}"
    );
    Ok(())
}
