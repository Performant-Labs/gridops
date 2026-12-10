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
//! `git` by its path.

use std::{
    collections::HashMap,
    convert::Infallible,
    fs,
    io::{self, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Output,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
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

/// Set in the rerun: the test's directory, the real `git`, and PATH without
/// the recording `git`.
const DIR_VAR: &str = "GRIDOPS_GIT_CACHE_TEST_DIR";
const GIT_VAR: &str = "GRIDOPS_GIT_CACHE_TEST_GIT";
const PATH_VAR: &str = "GRIDOPS_GIT_CACHE_TEST_PATH";
/// No step of a test may take longer than this.
const STEP: Duration = Duration::from_secs(60);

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
    fs::write(
        &recording,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            dir.join("git-calls").display(),
            git.display()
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
}

impl GitHub {
    /// How many upload-pack calls asked for `sha`'s objects.
    fn fetches(&self, sha: &str) -> usize {
        lock(&self.seen)
            .iter()
            .filter(|seen| seen.fetches(sha))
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
            }
            .fetches(sha)
        };
        let slow = lock(&self.slow).clone().filter(|sha| wanted(sha));
        lock(&self.seen).push(Seen {
            path: path.clone(),
            body: body.to_vec(),
            gzip,
        });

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
        Ok(response
            .status(status)
            .body(Full::from(stdout[end + gap..].to_vec()))?)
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
}

async fn fixture(run: Run) -> Result<Fixture> {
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
            .with_upstream(&base, Some(github_ca_file)),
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
        let pkt = |line: &str| format!("{:04x}{line}", line.len() + 4);
        let body = [
            pkt("command=fetch"),
            pkt("agent=git/2.53.0"),
            pkt("object-format=sha1"),
            "0001".to_owned(),
            pkt("thin-pack\n"),
            pkt("no-progress\n"),
            pkt("ofs-delta\n"),
            pkt("deepen 1\n"),
            pkt(&format!("want {sha}\n")),
            pkt("done\n"),
            "0000".to_owned(),
        ]
        .concat();
        let (body, content_encoding) = match encoding {
            Encoding::Identity => (body.into_bytes(), None),
            Encoding::Gzip => {
                let mut gzip =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                gzip.write_all(body.as_bytes())?;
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
        let mut request = client
            .post(format!("https://github.com/{OWNER}/{repo}/git-upload-pack"))
            .header("content-type", "application/x-git-upload-pack-request")
            .header("accept", "application/x-git-upload-pack-result")
            .header("git-protocol", "version=2")
            .header("user-agent", "git/2.53.0")
            .header("authorization", format!("basic {}", credential(token)));
        if let Some(content_encoding) = content_encoding {
            request = request.header("content-encoding", content_encoding);
        }
        let response = request.body(body).send().await?;
        let status = response.status().as_u16();
        Ok((status, response.bytes().await?.to_vec()))
    }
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

/// Every regular file under `root`.
fn files_under(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    Ok(files)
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

/// AC3: a fetch the cache can't serve (here a full one, without `deepen 1`)
/// goes to GitHub unchanged, even when the mirror holds the commit, and the
/// client gets the whole history.
#[tokio::test]
async fn a_fetch_without_depth_1_is_passed_through_to_github() -> Result<()> {
    let Some(run) = rerun("a_fetch_without_depth_1_is_passed_through_to_github")? else {
        return Ok(());
    };
    let fixture = fixture(run).await?;
    let (first, sha) = (fixture.commits[0].clone(), fixture.commits[1].clone());
    let shallow = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&shallow, &sha, false).await?;
    // The mirror now holds the commit, so only the request decides.
    run_git(
        &fixture.run,
        &fixture.mirror(WIDGETS),
        &["cat-file", "-e", &format!("{sha}^{{commit}}")],
    )
    .await
    .context("the depth-1 fetch did not put the commit in the mirror")?;

    let full = fixture.client(ADMIN, WIDGETS).await?;
    fixture.fetched(&full, &sha, true).await?;
    fixture
        .checked_out(&full, &fixture.widgets.bare, &sha)
        .await?;
    let is_shallow = run_git(
        &fixture.run,
        &full,
        &["rev-parse", "--is-shallow-repository"],
    )
    .await?;
    ensure!(is_shallow == "false", "a full fetch came back shallow");
    run_git(
        &fixture.run,
        &full,
        &["cat-file", "-e", &format!("{first}^{{commit}}")],
    )
    .await
    .context("the full fetch lacks the first commit")?;
    let passed = lock(&fixture.github.seen)
        .iter()
        .filter(|seen| seen.fetches(&sha) && !seen.gzip && !contains(&seen.body, b"deepen"))
        .count();
    ensure!(
        passed > 0,
        "GitHub never got the full fetch of {sha} (an upload-pack call without deepen)"
    );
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

/// AC6: the job's token is never in a log line, in the arguments of a child
/// the cache runs, or in a file the cache writes, whatever it did with it:
/// a refresh, a served fetch, a refusal and a pass-through.
#[tokio::test]
async fn no_token_reaches_a_log_line_a_childs_arguments_or_a_file() -> Result<()> {
    let Some(run) = rerun("no_token_reaches_a_log_line_a_childs_arguments_or_a_file")? else {
        return Ok(());
    };
    let captured = Captured::default();
    let writer = captured.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .try_init()
        .map_err(|error| anyhow::anyhow!("{error}"))?;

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
    let passed = fixture.client(READER, WIDGETS).await?;
    fixture.fetched(&passed, &sha, true).await?;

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
        for file in files_under(&fixture.root)? {
            ensure!(
                !contains(&fs::read(&file)?, secret.as_bytes()),
                "a token is in {}",
                file.display()
            );
        }
        let lines = String::from_utf8_lossy(&lock(&captured.0)).into_owned();
        ensure!(
            !lines.contains(secret.as_str()),
            "a token is in the log:\n{lines}"
        );
    }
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
