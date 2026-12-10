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
//! (one call per line, in `git-calls`) and then runs the real one, so a test
//! sees every git command the cache runs. The tests themselves run the real
//! `git` by its path. While a test holds pack making ([`HOLD`]), the
//! recording `git` makes every `upload-pack` and `pack-objects` the cache
//! runs wait (after recording it) until the test lets go.

use std::{
    collections::HashMap,
    convert::Infallible,
    fs,
    io::{self, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Output,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use base64::Engine as _;
use gridops_host_agent::git_cache;
use http_body_util::{BodyExt as _, Full};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use tokio::{io::AsyncWriteExt as _, process::Command};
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
/// How long GitHub holds a stalled fetch: longer than [`SOON`], so a cache
/// that waits it out fails the test.
const STALLED: Duration = Duration::from_secs(60);
/// The stall limit of the cache in [`fixture_with_stall_limit`].
const STALL_LIMIT: Duration = Duration::from_secs(2);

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
    let dir = std::env::temp_dir().join(format!("gridops-git-cache-{}", uuid::Uuid::new_v4()));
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
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{calls}'\ncase \" $* \" in {held}) while [ -e '{hold}' ]; do sleep 0.1; done ;; esac\nexec '{git}' \"$@\"\n",
            calls = dir.join("git-calls").display(),
            hold = dir.join(HOLD).display(),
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
    let output = command.output()?;
    let calls = fs::read_to_string(dir.join("git-calls")).unwrap_or_default();
    let _ = fs::remove_dir_all(&dir);
    ensure!(
        output.status.success(),
        "{test} failed\n--- stdout\n{}\n--- stderr\n{}\n--- the git commands the cache ran\n{calls}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(None)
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
    /// A commit whose next fetch GitHub holds for [`STALLED`], sending
    /// nothing: a transfer stalled on a lossy uplink. Only that one fetch.
    stalled: Mutex<Option<String>>,
}

impl GitHub {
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

    async fn answer(&self, request: Request<Incoming>) -> Result<Response<Full<Bytes>>> {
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
        let gzip = header("content-encoding").is_some_and(|encoding| encoding.contains("gzip"));
        let wanted = |sha: &str| {
            Seen {
                path: path.clone(),
                body: body.to_vec(),
                gzip,
                objects: None,
            }
            .fetches(sha)
        };
        let slow = lock(&self.slow).clone().filter(|sha| wanted(sha));
        let stalled = {
            let mut stalled = lock(&self.stalled);
            if stalled.as_deref().is_some_and(wanted) {
                stalled.take()
            } else {
                None
            }
        };
        let index = {
            let mut seen = lock(&self.seen);
            seen.push(Seen {
                path: path.clone(),
                body: body.to_vec(),
                gzip,
                objects: None,
            });
            seen.len() - 1
        };

        // `/<owner>/<repo>[.git]/<service>`, as GitHub takes both forms.
        let mut segments = path.trim_start_matches('/').splitn(3, '/');
        let (Some(owner), Some(repo), Some(service)) =
            (segments.next(), segments.next(), segments.next())
        else {
            return text(404, "Not Found");
        };
        let repo = repo.trim_end_matches(".git");
        let credential = header("authorization").and_then(|value| {
            value
                .split_once(' ')
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
                .map(|(_, credential)| credential.trim().to_owned())
        });
        match credential.and_then(|credential| self.readers.get(&credential)) {
            None => {
                return Ok(Response::builder()
                    .status(401)
                    .header("www-authenticate", "Basic realm=\"GitHub\"")
                    .body(Full::from("Unauthorized"))?);
            }
            Some(repositories) if !repositories.contains(&format!("{owner}/{repo}")) => {
                return text(404, "Repository not found.");
            }
            Some(_) => {}
        }
        if slow.is_some() {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if stalled.is_some() {
            tokio::time::sleep(STALLED).await;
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
        Ok(response.status(status).body(Full::from(answer))?)
    }
}

fn text(status: u16, body: &'static str) -> Result<Response<Full<Bytes>>> {
    Ok(Response::builder().status(status).body(Full::from(body))?)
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
async fn serve(github: Arc<GitHub>, acceptor: TlsAcceptor) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let github = Arc::clone(&github);
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(move |request| {
                    let github = Arc::clone(&github);
                    async move {
                        Ok::<_, Infallible>(github.answer(request).await.unwrap_or_else(|error| {
                            Response::builder()
                                .status(500)
                                .body(Full::from(format!("{error:#}")))
                                .unwrap_or_default()
                        }))
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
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
    // As GitHub, which serves any commit of the repository by its id.
    run_git(
        run,
        &bare,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    )
    .await?;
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
    root: PathBuf,
    cache: git_cache::Handle,
    environment: Vec<(String, String)>,
    /// The stand-in GitHub's base URL, for a request that skips the cache.
    upstream: String,
}

async fn fixture(run: Run) -> Result<Fixture> {
    fixture_with(run, git_cache::DEFAULT_STALL_LIMIT).await
}

/// A [`fixture`] whose cache gives a stalled refresh up after [`STALL_LIMIT`].
async fn fixture_with_stall_limit(run: Run) -> Result<Fixture> {
    fixture_with(run, STALL_LIMIT).await
}

async fn fixture_with(run: Run, stall_limit: Duration) -> Result<Fixture> {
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
        stalled: Mutex::new(None),
    });
    let (acceptor, github_ca) = tls()?;
    let base = serve(Arc::clone(&github), acceptor).await?;
    let github_ca_file = run.dir.join("github-ca.pem");
    fs::write(&github_ca_file, github_ca)?;

    // As systemd's StateDirectory: 0700, the agent user's.
    let state = run.dir.join("state");
    fs::create_dir(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    let root = state.join("git-cache");
    let cache = git_cache::start(
        git_cache::Config::new(root.clone(), "127.0.0.1:0".parse()?)
            .with_upstream(&base, Some(github_ca_file))
            .with_stall_limit(stall_limit),
    )
    .await?;
    let environment = runner_environment(&cache.runner_args())?;
    Ok(Fixture {
        run,
        github,
        widgets,
        commits,
        secret,
        root,
        cache,
        environment,
        upstream: base,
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
        let mut request = upload_pack_post(
            &client,
            format!("https://github.com/{OWNER}/{repo}/git-upload-pack"),
            token,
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
    client
        .post(url)
        .header("content-type", "application/x-git-upload-pack-request")
        .header("accept", "application/x-git-upload-pack-result")
        .header("git-protocol", "version=2")
        .header("user-agent", "git/2.53.0")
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
/// reset: on Io on 2026-12-10 a checkout waited 30 minutes that way. The
/// cache warns that the refresh failed.
#[tokio::test]
async fn a_refresh_that_stalls_is_given_up_and_the_fetch_passed_through() -> Result<()> {
    let Some(run) = rerun("a_refresh_that_stalls_is_given_up_and_the_fetch_passed_through")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let fixture = fixture_with_stall_limit(run).await?;
    let sha = fixture.commits[1].clone();
    *lock(&fixture.github.stalled) = Some(sha.clone());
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
    let fixture = fixture(run).await?;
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
        let dir = std::env::temp_dir().join(format!("gridops-git-cache-{}", uuid::Uuid::new_v4()));
        let root = dir.join("git-cache");
        let started = git_cache::start(git_cache::Config::new(root.clone(), listen.parse()?)).await;
        let created = root.exists();
        let _ = fs::remove_dir_all(&dir);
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
/// bitmap written while it was shallow (Io's, 2026-12-10) is never served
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

/// #315 AC4 and AC5: the check runs off the job's path. While it is held
/// (its `upload-pack` or `pack-objects` waits), the history fetch that made
/// the mirror whole and the next one are each passed through and get
/// GitHub's answer at once; the check did run (a pack was being made with
/// no fetch served); once it is let go, the next full fetch is served from
/// the mirror and is whole.
#[tokio::test]
async fn a_history_fetch_while_the_mirror_is_verified_is_passed_through_and_the_next_after_is_served()
-> Result<()> {
    let Some(run) = rerun(
        "a_history_fetch_while_the_mirror_is_verified_is_passed_through_and_the_next_after_is_served",
    )?
    else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let history = history(&fixture).await?;
    let direct = fixture.direct(&FULL).await?;
    let job = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&job, &history.head, false).await?;

    fixture.hold_pack_making()?;
    let mark = fixture.calls().len();
    for (index, which) in [
        "the history fetch that makes the mirror whole",
        "the next history fetch",
    ]
    .into_iter()
    .enumerate()
    {
        let reached = fixture.github.fetch_calls();
        let job = fixture.client(ADMIN, WIDGETS).await?;
        tokio::time::timeout(SOON, fixture.checkout_fetch(&job, &FULL))
            .await
            .context(format!(
                "{which} got no answer within {SOON:?} while the check's pack making was held: the cache waited for the check, or served it from the mirror before it was verified"
            ))??;
        ensure!(
            fixture.github.fetch_calls() > reached,
            "{which} never reached GitHub while the mirror's check was held"
        );
        fixture.same_result(&job, &direct).await?;
        if index == 0 {
            ensure!(
                !fixture.mirror_is_shallow().await?,
                "the history fetch did not make the mirror whole"
            );
            let deadline = Instant::now() + SOON;
            while fixture.pack_making_since(mark).is_empty() {
                ensure!(
                    Instant::now() < deadline,
                    "no check of the mirror made whole ran within {SOON:?}: the cache made no pack after it ({:?})",
                    fixture.calls().get(mark..)
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }

    fixture.release_pack_making()?;
    let served = fixture.until_served(&FULL).await?;
    fixture.same_result(&served, &direct).await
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
