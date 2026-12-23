//! Setting up connections to GitHub within a bound (#401).
//!
//! On a lossy link some connections hang while they are set up, most of them
//! in the TLS handshake after TCP connected, and a new one usually works at
//! once. So a connection that is not set up (TCP connect, a host proxy's
//! tunnel and the whole TLS handshake) within the bound
//! ([`super::DEFAULT_CONNECT_BOUND`]) is given up and another is tried.
//!
//! - **The cache's own requests** ([`retried`]): `reqwest`'s connect timeout
//!   is the bound, and only a failure to connect is tried again, so nothing
//!   GitHub may have got is sent twice.
//! - **The cache's `git fetch`** ([`SetUp`]): git has no setting for it, and
//!   libcurl's own limit is 300 s. git's trace of its HTTP traffic, on its
//!   stderr, says when it starts on a connection and when it sends a request
//!   on it; a connection between the two past the bound is hung. git still
//!   makes the connection itself, so its trust roots and the host's proxy
//!   variables apply as they are, and TLS stays between git and GitHub. The
//!   trace has headers (git redacts `Authorization`) and no data; it is read
//!   in memory, line by line, and never kept or logged. A git whose trace
//!   cannot be read is not bounded, which is a warning, once (#404).

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt as _, AsyncRead, BufReader},
    time::{Instant, timeout_at},
};

/// How many connections one of the cache's own requests is given: with the
/// default bound, the 30 s a single one had before #401.
const REQUEST_CONNECTIONS: usize = 3;

/// What makes git write its trace of its HTTP traffic to its stderr, without
/// the data sent and received, and with credentials redacted.
pub(super) const TRACE: [(&str, &str); 3] = [
    ("GIT_TRACE_CURL", "2"),
    ("GIT_TRACE_CURL_NO_DATA", "1"),
    ("GIT_TRACE_REDACT", "1"),
];

/// What `ask` gives, asked again at once, on a new connection, while it
/// fails because it got none (`unconnected`), up to [`REQUEST_CONNECTIONS`]
/// times in all. Any other failure is the answer: GitHub may have got the
/// request.
pub(super) async fn retried<T, E, F>(
    mut ask: impl FnMut() -> F,
    unconnected: impl Fn(&E) -> bool,
) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
{
    let mut connections = 1;
    loop {
        match ask().await {
            Err(error) if connections < REQUEST_CONNECTIONS && unconnected(&error) => {
                tracing::debug!(
                    "Git cache: no connection to GitHub for a request (attempt {connections} of {REQUEST_CONNECTIONS}); trying a new one"
                );
                connections += 1;
            }
            answer => return answer,
        }
    }
}

/// Whether the agent has warned that it cannot read its git's trace: it is
/// the same git at every fetch, so once is enough.
static WARNED: AtomicBool = AtomicBool::new(false);

/// A connection of git's was not set up within the bound.
pub(super) struct Hung;

/// How far a `git` started with [`TRACE`] is with its connection.
enum Stage {
    /// It has traced nothing the cache can read yet. A git that never does is
    /// never cut.
    Silent,
    /// It has been setting one up since then.
    SettingUp(Instant),
    /// It sent a request: the stall limit is the guard from here on.
    Up,
}

/// Follows the connections of one `git` through its trace.
pub(super) struct SetUp {
    bound: Duration,
    stage: Stage,
}

impl SetUp {
    pub(super) fn new(bound: Duration) -> Self {
        Self {
            bound,
            stage: Stage::Silent,
        }
    }

    /// Reads git's `stderr` to its end and answers what git said on it, the
    /// trace left out; or [`Hung`], as soon as a connection is not set up
    /// within the bound.
    pub(super) async fn follow(mut self, stderr: impl AsyncRead + Unpin) -> Result<String, Hung> {
        let mut stderr = BufReader::new(stderr);
        let mut said = String::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            let reading = stderr.read_until(b'\n', &mut line);
            let read = match self.stage {
                Stage::SettingUp(since) => timeout_at(since + self.bound, reading)
                    .await
                    .map_err(|_| Hung)?,
                Stage::Silent | Stage::Up => reading.await,
            };
            if !read.is_ok_and(|read| read > 0) {
                return Ok(said);
            }
            let text = String::from_utf8_lossy(&line);
            match traced(&text) {
                Some(event) => self.traced(event),
                None if timed(&text) => self.unreadable(),
                None => said.push_str(&text),
            }
        }
    }

    /// Warns, once for the agent, that git's trace cannot be read. The
    /// warning quotes nothing of it: it has headers.
    fn unreadable(&self) {
        if matches!(self.stage, Stage::Silent) && !WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "Git cache: cannot read the HTTP trace of this machine's `git`, so a connection of its fetches into the mirrors that hangs while it is set up is not given up after {:?}; another build of git may fix it",
                self.bound
            );
        }
    }

    fn traced(&mut self, event: &str) {
        if sends_request(event) {
            self.stage = Stage::Up;
            return;
        }
        // libcurl says `Trying <address>` when it opens a connection: git's
        // first, or a new one later because GitHub closed that.
        let opens = event
            .strip_prefix("== Info:")
            .is_some_and(|info| info.trim_start().starts_with("Trying "));
        match self.stage {
            Stage::Silent => self.stage = Stage::SettingUp(Instant::now()),
            Stage::Up if opens => self.stage = Stage::SettingUp(Instant::now()),
            Stage::Up | Stage::SettingUp(_) => {}
        }
    }
}

/// What a line of git's trace of its HTTP traffic says, such as
/// `== Info: …` or `=> Send header: …`, after the time and the place in
/// git's source it starts with; `None` for a line that is not the trace's.
fn traced(line: &str) -> Option<&str> {
    if !line.starts_with(|first: char| first.is_ascii_digit()) {
        return None;
    }
    let (_, place) = line.split_once(" http.c:")?;
    Some(
        place
            .trim_start_matches(|digit: char| digit.is_ascii_digit())
            .trim(),
    )
}

/// Whether `line` starts with a time as every line of git's trace does
/// (`15:12:01.123456 `), whatever follows it.
fn timed(line: &str) -> bool {
    const FORM: &str = "00:00:00.";
    line.len() > FORM.len()
        && FORM.bytes().zip(line.bytes()).all(|(form, byte)| {
            if form == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == form
            }
        })
}

/// Whether `event` is the request line of a request sent to GitHub, which
/// takes a connection that is set up. A `CONNECT` is not one: it asks the
/// host's proxy for the tunnel the TLS handshake then goes through.
fn sends_request(event: &str) -> bool {
    let Some(header) = event.strip_prefix("=> Send header: ") else {
        return false;
    };
    let words: Vec<&str> = header.split_whitespace().collect();
    matches!(words.as_slice(), [method, _, version]
        if *method != "CONNECT" && version.starts_with("HTTP/"))
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, Mutex, PoisonError},
        time::Duration,
    };

    use anyhow::{Result, ensure};

    use super::SetUp;

    const BOUND: Duration = Duration::from_secs(10);

    /// The log lines of a test, at every level.
    #[derive(Clone, Default)]
    struct Logged(Arc<Mutex<Vec<u8>>>);

    impl Logged {
        fn start(&self) -> tracing::subscriber::DefaultGuard {
            let writer = self.clone();
            tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::TRACE)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish(),
            )
        }

        fn text(&self) -> String {
            let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            String::from_utf8_lossy(&bytes).into_owned()
        }
    }

    impl io::Write for Logged {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What `git` said on `stderr`, its trace left out.
    async fn said(stderr: &str) -> Result<String> {
        SetUp::new(BOUND)
            .follow(stderr.as_bytes())
            .await
            .map_err(|_| anyhow::anyhow!("a connection was found hung"))
    }

    /// #404: a git whose trace does not name its source as `http.c` (one
    /// built from another directory names `../http.c`, one built without
    /// source lines names none) is not bounded. That is a warning, once for
    /// the agent and not at every fetch, and its trace is in neither the
    /// warning nor what git is taken to have said, which a failed fetch logs.
    /// The only test that may set the warning off: it is once per process.
    #[tokio::test]
    async fn a_trace_that_cannot_be_read_is_one_warning_and_never_quoted() -> Result<()> {
        let logged = Logged::default();
        let _logging = logged.start();
        for place in ["../http.c:914           ", ""] {
            let stderr = format!(
                "15:12:01.123456 {place}== Info:   Trying 192.0.2.7:443...\n\
                 15:12:01.223456 {place}=> Send header: GET /acme/widgets/info/refs HTTP/2\n\
                 15:12:01.223456 {place}=> Send header: authorization: Basic <redacted>\n\
                 15:12:01.323456 {place}<= Recv header: x-trace-marker: 1\n\
                 fatal: unable to access the repository\n"
            );
            let said = said(&stderr).await?;
            ensure!(
                said == "fatal: unable to access the repository\n",
                "git's trace is taken for what git said: {said}"
            );
        }
        let log = logged.text();
        let warnings = log.lines().filter(|line| line.contains(" WARN ")).count();
        ensure!(
            warnings == 1,
            "expected one warning for the two fetches, got {warnings}; the log:\n{log}"
        );
        for traced in [
            "15:12:01",
            "192.0.2.7",
            "header",
            "authorization",
            "x-trace-marker",
            "acme",
        ] {
            ensure!(
                !log.contains(traced),
                "the log has {traced:?} of git's trace:\n{log}"
            );
        }
        Ok(())
    }

    /// A trace the cache reads is no warning, and what git says beside it is
    /// kept, a line that starts with a number included.
    #[tokio::test]
    async fn a_trace_that_is_read_is_no_warning_and_gits_own_lines_are_kept() -> Result<()> {
        let logged = Logged::default();
        let _logging = logged.start();
        let said = said(
            "15:12:01.123456 http.c:914              == Info:   Trying 192.0.2.7:443...\n\
             15:12:01.223456 http.c:861              => Send header: GET /a/b HTTP/2\n\
             404 is what the server answered\n\
             15:12 is no trace's time\n\
             fatal: unable to access the repository\n",
        )
        .await?;
        ensure!(
            said == "404 is what the server answered\n\
                     15:12 is no trace's time\n\
                     fatal: unable to access the repository\n",
            "not git's own lines: {said}"
        );
        let log = logged.text();
        ensure!(!log.contains(" WARN "), "a warning was logged:\n{log}");
        Ok(())
    }
}
