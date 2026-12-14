//! The Playwright browser prefetch (#335): with `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on`, the agent
//! asks the npm registry for the latest `playwright-core` version, asks Playwright itself (a
//! `--dry-run` in a hardened container of the remembered GitHub runner image) which
//! `<browser>-<revision>` folders that version pins, and, when the store lacks one of the kinds it
//! already holds, installs them in the same container into a fresh `playwright-cache/prefetch/`
//! child, which then goes through the existing harvest and is removed. A check runs at agent start
//! (or, while the agent knows no runner image yet, at the first round after a GitHub Prepare or
//! Start names one), then once a day, and at once when a runner's folder shows a revision the store
//! lacks.
//!
//! The Docker side runs against a stand-in `docker` CLI (its own, so this file merges cleanly with
//! the other Docker tests): the runner part is `tests/playwright_cache.rs`'s, and its `run` also
//! plays Playwright's `npx` (a container whose `--entrypoint` is `npx`): the dry run prints, in
//! Playwright 1.63's format, one block per folder that `pins` names for the requested kinds, and
//! the install writes those folders into the mounted prefetch folder as Playwright lays them out.
//! The registry is a stand-in HTTP server on loopback. Nothing downloads a browser.
//!
//! Store entries come from a harvest at Cleanup (as in `tests/playwright_cache.rs`), so the tests
//! never write a manifest. Every `run` of the stand-in is kept, in order, under `runs/`.
//!
//! The contract these tests fix (F provides these names):
//! - `playwright_cache::prefetch_enabled(Option<&str>) -> bool`: only `Some("on")`.
//! - `playwright_cache::Prefetch` (`Clone`; clones share the decision state):
//!   `Prefetch::new(PlaywrightCache)`, `with_registry(base_url)` (For tests: the registry's base
//!   URL, read at `<base>/playwright-core/latest`), and `with_warm_interval(Duration)` (For tests:
//!   the daily check's interval, default 24 h).
//! - `docker::prefetch_playwright_browsers(&Prefetch)`, answering `()`: one round of the prefetch
//!   loop. It looks for sightings in `runners/*/`, decides whether a check is due (at start, by the
//!   day, by a new sighting; never while one runs, never in the hour's back-off after a failure,
//!   never while no runner image is known, which is a wait and no failure), and runs the check to
//!   its end (harvest and removal included) before it returns.

use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    fmt::Write as _,
    fs, io,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use gridops_core::{
    fleet::{
        Architecture, CiTarget, ExecutionOs, ExternalId, GitlabConnectionId, ResourceRequest,
        RuntimeKind,
        ids::{BootstrapReference, PreparedEnvironmentId, ProfileId, Revision},
        protocol::{
            agent::{
                AgentOperation, ExecutionConfiguration, PrepareEnvironment, PreparedWorkload,
                RunnerMode, StartRunner,
            },
            primitives::{ImageReference, WireTimestamp},
        },
    },
    provisioning::GITLAB_READY_MARKER,
};
use gridops_host_agent::{
    docker::{self, DockerRuntime},
    helper::{Bootstrap, HelperRequest, HelperResponse, RuntimeHelper},
    playwright_cache::{self, PlaywrightCache, Prefetch},
};
use http_body_util::Full;
use hyper::{Request, Response, body::Bytes, body::Incoming, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::json;

/// The runner image every Start here names, so the image the cache remembers.
const IMAGE: &str = "registry.example/pl-runner:pinned";
/// Another GitHub runner image, which only a Prepare names: to tell the image a Prepare made known
/// from the one a Start would.
const PREPARED_IMAGE: &str = "registry.example/pl-runner:prepared";
/// The image of a GitLab job, which the Playwright cache never uses.
const GITLAB_IMAGE: &str = "registry.example/gitlab-job:pinned";
/// Playwright's own marker of a finished install (playwright-core 1.63.0, `markerFilePath`).
const COMPLETE: &str = "INSTALLATION_COMPLETE";
/// The variable that points Playwright at its browsers folder.
const VARIABLE: &str = "PLAYWRIGHT_BROWSERS_PATH";
/// The label every runner container of the agent carries; a prefetch container must not.
const RUNNER_LABEL: &str = "io.gridops.fleet.environment";
const PLENTY: u64 = 10 * 1024 * 1024 * 1024;
const STAND_IN_VAR: &str = "STAND_IN_PLAYWRIGHT_PREFETCH_DOCKER";
/// The id the stand-in gives the one runner container it creates.
const CONTAINER_ID: &str = "fake-container-id";
/// The store a machine has before a bump: one Playwright release's Chromium set.
const STORE_1228: [&str; 3] = [
    "chromium-1228",
    "chromium_headless_shell-1228",
    "ffmpeg-1011",
];
/// What `playwright@1.63.0 install --dry-run chromium` names: the store above.
const PINS_1228: [(&str, &str); 3] = [
    ("chromium", "chromium-1228"),
    ("chromium", "chromium_headless_shell-1228"),
    ("chromium", "ffmpeg-1011"),
];
/// What the next release (1.64.0) names for `chromium`: two new revisions, the same ffmpeg.
const PINS_1229: [(&str, &str); 3] = [
    ("chromium", "chromium-1229"),
    ("chromium", "chromium_headless_shell-1229"),
    ("chromium", "ffmpeg-1011"),
];

/// A `docker` CLI for one runner container, and for Playwright's `npx` in the prefetch container.
/// Files beside it: `calls` (every call, one line), `runs/NNN` (each `run`'s arguments,
/// NUL-separated, in order), `create-args`, `inspect-mounts`, `environment`, `removed`, `ps-output`
/// and `marker` as in `tests/playwright_cache.rs`, `state-dir` (the only tree a `run` may touch),
/// and for `npx`: `pins` (`<kind> <folder>` per line), `dry-run-output` (when present, printed by
/// the dry run instead), `dry-run-fails`, `dry-run-block` (the dry run writes `dry-run-started`,
/// then waits for `release`), `partial` (folders the install leaves without its marker),
/// `install-fails` and `image` (the image Playwright runs in, when not [`IMAGE`]); and
/// `unsupported`.
const STAND_IN: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "$*" >> "$d/calls"
image=$(cat "$d/image" 2>/dev/null || printf '%s' 'registry.example/pl-runner:pinned')
cmd=$1; shift
if [ "$cmd" = container ]; then cmd=$1; shift; fi
field_of() { printf '%s\n' "$2" | tr ',' '\n' | sed -n -e "s/^$1=//p"; }
source_of() { field_of source "$1"; field_of src "$1"; }
target_of() { field_of target "$1"; field_of dst "$1"; field_of destination "$1"; }
listing() { (cd "$1" && find . -mindepth 1 | sed 's|^\./|  |' | LC_ALL=C sort); }
# Playwright's `npx playwright@<version> install [--dry-run] <kinds>` in the prefetch container.
npx() {
  state=$(cat "$d/state-dir")
  target=; prev=; after=; rest=()
  for a in "$@"; do
    case "$prev" in
      -e|--env) case "$a" in PLAYWRIGHT_BROWSERS_PATH=*) target=${a#PLAYWRIGHT_BROWSERS_PATH=} ;; esac ;;
    esac
    case "$a" in --env=PLAYWRIGHT_BROWSERS_PATH=*) target=${a#--env=PLAYWRIGHT_BROWSERS_PATH=} ;; esac
    if [ -n "$after" ]; then rest+=("$a"); elif [ "$a" = "$image" ]; then after=yes; fi
    prev=$a
  done
  src=; prev=
  for a in "$@"; do
    if [ "$prev" = --mount ] && [ -n "$target" ] && [ "$(target_of "$a" | head -n 1)" = "$target" ]; then
      src=$(source_of "$a" | head -n 1)
    fi
    prev=$a
  done
  case "$src" in
    "$state"/?*) ;;
    *) printf 'npx %s\n' "$*" >> "$d/unsupported"; echo "stand-in docker: no mount of the browsers folder in the state directory" >&2; exit 1 ;;
  esac
  dry=no; install=no; kinds=(); version=
  for a in "${rest[@]}"; do
    case "$a" in
      --dry-run) dry=yes ;;
      install) install=yes ;;
      playwright@*) version=$a ;;
      chromium|firefox|webkit) [ "$install" = yes ] && kinds+=("$a") ;;
    esac
  done
  names=$(for kind in "${kinds[@]}"; do sed -n "s/^$kind //p" "$d/pins" 2>/dev/null; done | awk '!seen[$0]++')
  if [ "$dry" = yes ]; then
    if [ -e "$d/dry-run-block" ]; then
      touch "$d/dry-run-started"
      i=0; while [ ! -e "$d/release" ] && [ "$i" -lt 600 ]; do sleep 0.05; i=$((i + 1)); done
    fi
    if [ -e "$d/dry-run-fails" ]; then echo "npm error 404 Not Found - GET https://registry.npmjs.org/$version" >&2; exit 1; fi
    if [ -e "$d/dry-run-output" ]; then cat "$d/dry-run-output"; exit 0; fi
    for name in $names; do
      browser=${name%-*}; revision=${name##*-}
      printf 'Stand-in %s (playwright %s v%s)\n' "$browser" "$(printf '%s' "$browser" | tr _ -)" "$revision"
      printf '  Install location:    %s/%s\n' "$target" "$name"
      printf '  Download url:        https://cdn.playwright.dev/builds/%s/%s/%s-linux.zip\n\n' "$browser" "$revision" "$browser"
    done
    exit 0
  fi
  for name in $names; do
    dir="$src/$name"
    mkdir -p "$dir/bin"
    printf '%s installed by %s\n' "$name" "$version" > "$dir/bin/browser"
    chmod 755 "$dir/bin/browser"
    ln -s browser "$dir/bin/browser-alias"
    # Playwright 1.63 unpacks Chromium's deb.deps 0600 as the job's user: unreadable by the agent.
    printf 'deps of %s\n' "$name" > "$dir/deb.deps"
    chmod 000 "$dir/deb.deps"
    grep -qxF "$name" "$d/partial" 2>/dev/null || : > "$dir/INSTALLATION_COMPLETE"
  done
  if [ -e "$d/install-fails" ]; then echo "stand-in npx: install failed: ENOSPC: no space left on device" >&2; exit 1; fi
  exit 0
}
case "$cmd" in
  version) echo linux/amd64 ;;
  info) echo stand-in-engine ;;
  pull) exit 0 ;;
  image)
    case "$*" in
      *WorkingDir*) echo /actions-runner ;;
      *'{{.Id}}'*) echo "sha256:$(printf '%064d' 0)" ;;
      inspect*) printf '[{"Id":"sha256:0","Config":{"WorkingDir":"/actions-runner"}}]\n' ;;
      *) exit 0 ;;
    esac ;;
  inspect)
    case "$*" in
      *'{{.Id}}'*) echo "Error: No such object: ${!#}" >&2; exit 1 ;;
    esac
    if [ -e "$d/removed" ]; then echo "Error: No such object: ${!#}" >&2; exit 1; fi
    case "$*" in
      *State.Running*Labels*) echo "true $(cat "$d/environment" 2>/dev/null)" ;;
      *Mounts*) cat "$d/inspect-mounts" 2>/dev/null ;;
      *WorkingDir*) echo /actions-runner ;;
      *State.Status*) echo "running 0" ;;
      *State.Running*) echo true ;;
      *State.ExitCode*) echo 0 ;;
      *Labels*) cat "$d/environment" 2>/dev/null ;;
      *) printf '[{"Id":"%s","Config":{"Image":"%s","WorkingDir":"/actions-runner"}}]\n' "${!#}" "$(head -n 1 "$d/inspect-mounts" 2>/dev/null)" ;;
    esac ;;
  create)
    printf '%s\0' "$@" > "$d/create-args"
    rm -f "$d/removed"
    echo fake-container-id ;;
  start) cat > /dev/null ;;
  logs) cat "$d/marker" 2>/dev/null ;;
  kill|stop) echo "${!#}" ;;
  rm)
    # Only the runner container is ever there; any other name (a leftover prefetch container) is
    # already gone, which `docker rm -f` does not report as an error.
    if [ "${!#}" = fake-container-id ]; then touch "$d/removed"; fi
    echo "${!#}" ;;
  volume)
    # The overlay volumes of the tool store's units (#377): `ls` answers the names in `volumes`,
    # `inspect` each one's `o` option from `volume-options`, `prune` is recorded in `pruned`.
    case "$1" in
      ls) cat "$d/volumes" 2>/dev/null || true ;;
      inspect) cat "$d/volume-options" 2>/dev/null || true ;;
      prune) printf '%s\n' "$*" >> "$d/pruned" ;;
      *) printf '%s\n' "volume $*" >> "$d/unsupported"; exit 2 ;;
    esac ;;
  ps|ls)
    all=no; fmt=; prev=
    for a in "$@"; do
      case "$a" in --all) all=yes ;; --format=*) fmt=${a#--format=} ;; --*) ;; -*a*) all=yes ;; esac
      [ "$prev" = --format ] && fmt=$a
      prev=$a
    done
    [ -f "$d/ps-output" ] || exit 0
    while read -r status environment; do
      [ -n "$environment" ] || continue
      [ "$all" = yes ] || [ "$status" = running ] || continue
      case "$fmt" in
        *Labels*) echo "io.gridops.fleet.environment=$environment" ;;
        *Label*) echo "$environment" ;;
        *) echo "id-$environment" ;;
      esac
    done < "$d/ps-output" ;;
  run)
    mkdir -p "$d/runs"
    printf '%s\0' "$@" > "$d/runs/$(printf '%03d' "$(find "$d/runs" -mindepth 1 | wc -l)")"
    entrypoint=; prev=
    for a in "$@"; do [ "$prev" = --entrypoint ] && entrypoint=$a; prev=$a; done
    case "$entrypoint" in npx|*/npx) npx "$@" ;; esac
    state=$(cat "$d/state-dir")
    prev=; src=
    for a in "$@"; do
      case "$prev" in
        -v|--volume) case "$a" in *:/w|*:/w:*) src=${a%%:/w*} ;; esac ;;
        --mount) case ",$a," in *,target=/w,*|*,dst=/w,*|*,destination=/w,*) src=$(source_of "$a" | head -n 1) ;; esac ;;
      esac
      prev=$a
    done
    script=; prev=
    for a in "$@"; do [ "$prev" = -c ] && script=$a; prev=$a; done
    case "$src" in
      "$state"/?*)
        case "$script" in
          *chmod*) sh -c "$script" sh "$src" ;;
          *) chmod -R u+w "$src" && find "$src" -mindepth 1 -delete ;;
        esac ;;
      *) echo "stand-in docker: refusing to empty '$src'" >&2; exit 1 ;;
    esac ;;
  *)
    printf '%s\n' "$cmd $*" >> "$d/unsupported"
    echo "stand-in docker: unsupported command $cmd" >&2; exit 2 ;;
esac
"#;

/// In the rerun with the stand-in first on PATH: its directory. Otherwise reruns this binary's
/// test `test` that way and answers `None`.
fn stand_in(test: &str) -> Result<Option<PathBuf>> {
    if let Some(directory) = std::env::var_os(STAND_IN_VAR) {
        return Ok(Some(PathBuf::from(directory)));
    }
    // The runtime runs `docker` from PATH, which a test can't change for its own process, so it
    // reruns itself with the stand-in first.
    let directory_temp = tempfile::Builder::new()
        .prefix("gridops-playwright-prefetch-")
        .tempdir()?;
    let directory = directory_temp.path().to_path_buf();
    let script = directory.join("docker");
    fs::write(&script, STAND_IN)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    fs::create_dir(directory.join("state"))?;
    fs::write(
        directory.join("state-dir"),
        directory.join("state").display().to_string(),
    )?;
    fs::write(directory.join("marker"), format!("{GITLAB_READY_MARKER}\n"))?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture"])
        .env(
            "PATH",
            format!("{}:{}", directory.display(), std::env::var("PATH")?),
        )
        .env(STAND_IN_VAR, &directory)
        .output()?;
    let calls = fs::read_to_string(directory.join("calls")).unwrap_or_default();
    let unsupported = fs::read_to_string(directory.join("unsupported")).unwrap_or_default();
    make_writable(&directory);
    ensure!(
        output.status.success(),
        "{test} failed with the stand-in Docker\n--- stdout\n{}\n--- stderr\n{}\n--- docker calls\n{calls}\n--- docker calls the stand-in could not answer\n{unsupported}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(None)
}

/// Gives the owner write access to every folder under `path`, so it can be cleaned up.
fn make_writable(path: &Path) {
    let mut pending = vec![path.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&next) else {
            continue;
        };
        if metadata.is_dir() {
            let _ = fs::set_permissions(&next, fs::Permissions::from_mode(0o755));
            if let Ok(entries) = fs::read_dir(&next) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// The stand-in registry.
// ---------------------------------------------------------------------------------------------

/// The npm registry, on loopback: answers `GET /playwright-core/latest` with what the test set,
/// anything else with 404, and keeps each request's path and `User-Agent`.
#[derive(Default)]
struct Registry {
    answer: Mutex<(u16, String)>,
    requests: Mutex<Vec<(String, String)>>,
}

impl Registry {
    /// `latest` names `version`, as the real document does (a package.json).
    fn version(&self, version: &str) {
        self.answer(
            200,
            json!({
                "name": "playwright-core",
                "version": version,
                "dist": {"tarball": format!("https://registry.npmjs.org/playwright-core/-/playwright-core-{version}.tgz")},
            })
            .to_string(),
        );
    }

    fn answer(&self, status: u16, body: String) {
        *lock(&self.answer) = (status, body);
    }

    /// How many times `latest` was asked for.
    fn reads(&self) -> usize {
        lock(&self.requests)
            .iter()
            .filter(|(path, _)| path == "/playwright-core/latest")
            .count()
    }

    fn requests(&self) -> Vec<(String, String)> {
        lock(&self.requests).clone()
    }

    fn respond(&self, request: &Request<Incoming>) -> Response<Full<Bytes>> {
        let path = request.uri().path().to_owned();
        let agent = request
            .headers()
            .get(hyper::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        lock(&self.requests).push((path.clone(), agent));
        let (status, body) = if path == "/playwright-core/latest" {
            lock(&self.answer).clone()
        } else {
            (404, r#"{"error":"Not found"}"#.to_owned())
        };
        let mut response = Response::new(Full::from(body));
        *response.status_mut() =
            hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::IM_A_TEAPOT);
        response
    }
}

/// Serves `registry` over plain HTTP on a free loopback port; answers its base URL.
async fn serve(registry: Arc<Registry>) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let response = registry.respond(&request);
                    async move { Ok::<_, Infallible>(response) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(format!("http://{address}"))
}

// ---------------------------------------------------------------------------------------------
// Log capture.
// ---------------------------------------------------------------------------------------------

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

    /// The `Playwright cache:` warnings logged so far.
    fn warnings(&self) -> Vec<String> {
        self.lines()
            .lines()
            .filter(|line| line.contains(" WARN ") && line.contains("Playwright cache:"))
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

// ---------------------------------------------------------------------------------------------
// Runners (as in `tests/playwright_cache.rs`).
// ---------------------------------------------------------------------------------------------

fn new_environment() -> Result<PreparedEnvironmentId> {
    Ok(PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?)
}

/// An ephemeral runner of `target` in `image`, sharing the Docker socket or not.
fn prepared(target: CiTarget, image: &str, docker_socket: bool) -> Result<PrepareEnvironment> {
    Ok(PrepareEnvironment {
        execution_profile_id: ProfileId::try_new(uuid::Uuid::new_v4())?,
        profile_revision: Revision::new(1)?,
        workload: PreparedWorkload::CiRunner,
        target,
        runtime_kind: RuntimeKind::Docker,
        execution_os: ExecutionOs::Linux,
        architecture: Architecture::X64,
        mode: RunnerMode::Ephemeral,
        image: ImageReference::try_from(image.to_owned())?,
        labels: Vec::new(),
        configuration: ExecutionConfiguration {
            requires_docker_socket: docker_socket,
            ..ExecutionConfiguration::default()
        },
        resource_request: ResourceRequest::new(1_000, 1_024, 0)?,
        allocation_ids: Vec::new(),
    })
}

/// An ephemeral GitHub runner in `image` that does not share the Docker socket.
fn github_prepared_in(image: &str) -> Result<PrepareEnvironment> {
    prepared(
        CiTarget::GithubRepository {
            installation_id: ExternalId::new(1)?,
            repository_id: ExternalId::new(1)?,
        },
        image,
        false,
    )
}

/// An ephemeral GitHub runner in [`IMAGE`] that does not share the Docker socket.
fn github_prepared() -> Result<PrepareEnvironment> {
    github_prepared_in(IMAGE)
}

/// A GitLab runner in [`GITLAB_IMAGE`] (which always shares the socket, or Prepare refuses it).
fn gitlab_prepared() -> Result<PrepareEnvironment> {
    prepared(
        CiTarget::GitlabProject {
            connection_id: GitlabConnectionId::new("gitlab-connection-1")?,
            project_id: ExternalId::new(42)?,
        },
        GITLAB_IMAGE,
        true,
    )
}

/// The Prepare of `prepared` for `environment`.
fn prepare_request(
    environment: PreparedEnvironmentId,
    prepared: PrepareEnvironment,
) -> HelperRequest {
    HelperRequest {
        environment_id: Some(environment),
        docker_socket: prepared.configuration.requires_docker_socket,
        prepared: None,
        bootstrap: None,
        operation: AgentOperation::PrepareEnvironment(prepared),
    }
}

fn github_prepare(environment: PreparedEnvironmentId) -> Result<HelperRequest> {
    Ok(prepare_request(environment, github_prepared()?))
}

fn github_start(environment: PreparedEnvironmentId) -> Result<HelperRequest> {
    let prepared = github_prepared()?;
    let start = StartRunner {
        prepared_environment_id: environment,
        execution_profile_id: prepared.execution_profile_id,
        profile_revision: prepared.profile_revision,
        bootstrap_reference: BootstrapReference::try_new(uuid::Uuid::new_v4())?,
        bootstrap_expires_at: WireTimestamp::from_millis(gridops_core::now_millis())?,
        resource_request: prepared.resource_request,
        allocation_ids: Vec::new(),
    };
    Ok(HelperRequest {
        environment_id: Some(environment),
        docker_socket: false,
        prepared: Some(prepared),
        bootstrap: Some(Bootstrap(
            json!({"kind": "github_jit", "jit_config": "jit-token"}).to_string(),
        )),
        operation: AgentOperation::StartRunner(start),
    })
}

fn cleanup_request(environment: PreparedEnvironmentId) -> Result<HelperRequest> {
    Ok(HelperRequest {
        environment_id: Some(environment),
        docker_socket: false,
        prepared: Some(github_prepared()?),
        bootstrap: None,
        operation: AgentOperation::Cleanup {
            expected_resource: serde_json::from_value(
                json!({"kind": "docker", "object_id": CONTAINER_ID}),
            )?,
        },
    })
}

fn is_succeeded(response: &HelperResponse) -> bool {
    matches!(response, HelperResponse::Succeeded { .. })
}

/// The last `docker create`'s arguments.
fn created_args(directory: &Path) -> Result<Vec<String>> {
    let bytes = fs::read(directory.join("create-args")).context("no container was created")?;
    Ok(bytes
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect())
}

/// Of the last runner's `docker create`, the store entries mounted read-only under
/// `/gridops-playwright/` (#357): each one's name, and its source.
fn read_only_entry_mounts(directory: &Path) -> Result<BTreeMap<String, String>> {
    Ok(created_args(directory)?
        .windows(2)
        .filter(|pair| pair[0] == "--mount")
        .filter(|pair| {
            pair[1].split(',').any(|field| {
                matches!(
                    field,
                    "readonly" | "ro" | "readonly=true" | "ro=true" | "readonly=1" | "ro=1"
                )
            })
        })
        .filter_map(|pair| {
            let name = mount_field(&pair[1], &["target", "destination", "dst"])?
                .strip_prefix("/gridops-playwright/")?;
            let source = mount_field(&pair[1], &["source", "src"])?;
            Some((name.to_owned(), source.to_owned()))
        })
        .collect())
}

/// Plays Docker's answer to Cleanup's `inspect` of the container the last Start created: the
/// image, then the source of each of its bind mounts.
fn inspect_like_docker(directory: &Path, environment: PreparedEnvironmentId) -> Result<()> {
    let created = created_args(directory)?;
    let mut answer = format!("{IMAGE}\n");
    for pair in created.windows(2) {
        if pair[0] == "--mount" {
            if let Some(source) = mount_field(&pair[1], &["source", "src"]) {
                answer.push_str(source);
                answer.push('\n');
            }
        }
    }
    fs::write(directory.join("inspect-mounts"), answer)?;
    fs::write(directory.join("environment"), environment.to_string())?;
    Ok(())
}

/// A field of a `--mount` value.
fn mount_field<'a>(value: &'a str, keys: &[&str]) -> Option<&'a str> {
    value
        .split(',')
        .filter_map(|field| field.split_once('='))
        .find(|(key, _)| keys.contains(key))
        .map(|(_, value)| value)
}

/// Writes a complete Playwright install `<folder>/<name>/`, as a job's install leaves one.
fn write_browser(folder: &Path, name: &str) -> Result<()> {
    let entry = folder.join(name);
    fs::create_dir_all(entry.join("bin"))?;
    fs::write(
        entry.join("bin").join("browser"),
        format!("{name} from a job\n"),
    )?;
    symlink("browser", entry.join("bin").join("browser-alias"))?;
    fs::write(entry.join(COMPLETE), "")?;
    Ok(())
}

/// The names in `folder`, sorted; none when it is missing.
fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Each name, then its manifest's, sorted: what a store holding exactly `names` lists.
fn store_listing(names: &[&str]) -> Vec<String> {
    let mut listing: Vec<String> = names
        .iter()
        .flat_map(|name| [(*name).to_owned(), format!("{name}.sha256")])
        .collect();
    listing.sort();
    listing
}

// ---------------------------------------------------------------------------------------------
// One machine: a state directory, its Playwright cache, a runtime with it, and the registry.
// ---------------------------------------------------------------------------------------------

struct Machine {
    directory: PathBuf,
    state: PathBuf,
    cache: PlaywrightCache,
    /// A runtime whose GitHub runners get `cache` (a clone: the remembered image is shared).
    runtime: DockerRuntime,
    registry: Arc<Registry>,
    base: String,
}

impl Machine {
    async fn new(directory: &Path) -> Result<Self> {
        let state = directory.join("state");
        let cache = PlaywrightCache::new(state.clone(), PLENTY);
        let registry = Arc::new(Registry::default());
        let base = serve(Arc::clone(&registry)).await?;
        Ok(Self {
            directory: directory.to_path_buf(),
            runtime: DockerRuntime::new(None, None).with_playwright_cache(cache.clone()),
            state,
            cache,
            registry,
            base,
        })
    }

    /// A fresh prefetch of this machine's cache, reading the stand-in registry: a new agent's.
    fn prefetch(&self) -> Prefetch {
        Prefetch::new(self.cache.clone()).with_registry(self.base.clone())
    }

    fn store(&self) -> PathBuf {
        self.state.join("playwright-cache").join("store")
    }

    fn prefetch_root(&self) -> PathBuf {
        self.state.join("playwright-cache").join("prefetch")
    }

    fn runners_root(&self) -> PathBuf {
        self.state.join("playwright-cache").join("runners")
    }

    /// Fills the store with complete installs of `names` the way a machine gets them: a GitHub
    /// runner of `runtime` downloads them and Cleanup harvests them. The Start also makes the
    /// cache of `runtime` remember the runner image.
    async fn harvest_with(&self, runtime: &DockerRuntime, names: &[&str]) -> Result<()> {
        let environment = new_environment()?;
        let started = runtime.call(github_start(environment)?).await;
        ensure!(is_succeeded(&started), "start: {started:?}");
        inspect_like_docker(&self.directory, environment)?;
        let folder = self.runners_root().join(environment.to_string());
        for name in names {
            write_browser(&folder, name)?;
        }
        let cleaned = runtime.call(cleanup_request(environment)?).await;
        ensure!(is_succeeded(&cleaned), "cleanup: {cleaned:?}");
        for name in names {
            ensure!(
                self.store().join(format!("{name}.sha256")).is_file(),
                "the harvest that sets up this test did not store {name}"
            );
        }
        Ok(())
    }

    async fn harvest(&self, names: &[&str]) -> Result<()> {
        self.harvest_with(&self.runtime, names).await
    }

    /// What Playwright's dry run names, and its install writes, for each kind.
    fn pins(&self, pins: &[(&str, &str)]) -> Result<()> {
        let text = pins.iter().fold(String::new(), |mut text, (kind, name)| {
            let _ = writeln!(text, "{kind} {name}");
            text
        });
        fs::write(self.directory.join("pins"), text)?;
        Ok(())
    }

    /// Makes the stand-in do something, or stop doing it.
    fn set(&self, file: &str, on: bool) -> Result<()> {
        let path = self.directory.join(file);
        if on {
            fs::write(path, "")?;
        } else if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Every `docker run` so far, in order: its arguments after `run`.
    fn runs(&self) -> Result<Vec<Vec<String>>> {
        let folder = self.directory.join("runs");
        names_in(&folder)
            .into_iter()
            .map(|name| {
                let bytes = fs::read(folder.join(name))?;
                Ok(bytes
                    .split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect())
            })
            .collect()
    }

    /// The prefetch containers so far: the `docker run`s whose program is `npx`.
    fn npx_runs(&self) -> Result<Vec<Vec<String>>> {
        Ok(self.runs()?.into_iter().filter(|run| is_npx(run)).collect())
    }

    /// A runner folder (no container) holding a copy of `copied` and an incomplete `downloading`:
    /// what a job downloading a revision looks like from the agent.
    fn runner_downloading(&self, copied: &[&str], downloading: &str) -> Result<PathBuf> {
        let folder = self.runners_root().join(new_environment()?.to_string());
        fs::create_dir_all(&folder)?;
        for name in copied {
            write_browser(&folder, name)?;
        }
        let partial = folder.join(downloading).join("bin");
        fs::create_dir_all(&partial)?;
        fs::write(partial.join("browser"), "half a download")?;
        Ok(folder)
    }
}

/// Whether `run`'s program is `npx` (`--entrypoint npx` or a path to it).
fn is_npx(run: &[String]) -> bool {
    run.windows(2).any(|pair| {
        pair[0] == "--entrypoint" && Path::new(&pair[1]).file_name() == Some("npx".as_ref())
    })
}

/// What follows the image in a `docker run`: the program's arguments.
fn after_image(run: &[String]) -> Result<&[String]> {
    after_image_in(run, IMAGE)
}

/// What follows `image` in a `docker run`; an error when the run is not of `image`.
fn after_image_in<'a>(run: &'a [String], image: &str) -> Result<&'a [String]> {
    let at = run.iter().position(|arg| arg == image).with_context(|| {
        format!("the prefetch container is not of the runner image {image}: {run:?}")
    })?;
    Ok(&run[at + 1..])
}

/// Every call of the stand-in `docker` so far, in order.
fn docker_calls(directory: &Path) -> Result<Vec<String>> {
    Ok(fs::read_to_string(directory.join("calls"))?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Whether a `docker` call looks for, pulls or runs an image.
fn uses_an_image(call: &str) -> bool {
    let call = call.strip_prefix("container ").unwrap_or(call);
    ["pull ", "images", "image ", "run "]
        .iter()
        .any(|prefix| call.starts_with(prefix))
}

/// A machine whose store an earlier agent's runners filled (so this agent's cache, fresh, knows no
/// runner image), with Playwright pinning `pins`.
async fn machine_with_no_image(directory: &Path, pins: &[(&str, &str)]) -> Result<Machine> {
    let machine = Machine::new(directory).await?;
    let earlier = DockerRuntime::new(None, None)
        .with_playwright_cache(PlaywrightCache::new(machine.state.clone(), PLENTY));
    machine.harvest_with(&earlier, &STORE_1228).await?;
    machine.pins(pins)?;
    Ok(machine)
}

fn is_dry_run(run: &[String]) -> bool {
    after_image(run).is_ok_and(|args| args.iter().any(|arg| arg == "--dry-run"))
}

/// The `<kinds>` a prefetch container was asked for, after `install` (and `--dry-run`).
fn kinds(run: &[String]) -> Result<Vec<String>> {
    let args = after_image(run)?;
    let at = args
        .iter()
        .position(|arg| arg == "install")
        .with_context(|| format!("no install in {args:?}"))?;
    Ok(args[at + 1..]
        .iter()
        .filter(|arg| *arg != "--dry-run")
        .cloned()
        .collect())
}

/// One round of the prefetch loop.
async fn round(prefetch: &Prefetch) {
    docker::prefetch_playwright_browsers(prefetch).await;
}

/// Waits up to `bound` for `path` to exist.
async fn until_exists(path: &Path, bound: Duration) -> Result<()> {
    let deadline = Instant::now() + bound;
    while !path.exists() {
        ensure!(
            Instant::now() < deadline,
            "{} did not appear within {bound:?}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// The bump of Acceptance 1: a store holding release 1.63's Chromium set, a runner image the cache
/// remembers, and a registry naming 1.64.0, which pins chromium-1229 and
/// chromium_headless_shell-1229 (and the same ffmpeg). Then one round.
async fn bump(directory: &Path) -> Result<Machine> {
    let machine = Machine::new(directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1229)?;
    machine.registry.version("1.64.0");
    round(&machine.prefetch()).await;
    Ok(machine)
}

// ---------------------------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------------------------

/// Design "Opt-in per machine": only the exact value `on` of `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH`
/// turns the prefetch on (Acceptance 5: off by default, nothing changes).
#[test]
fn only_the_value_on_turns_the_prefetch_on() {
    assert!(playwright_cache::prefetch_enabled(Some("on")));
    for off in [
        None,
        Some(""),
        Some("off"),
        Some("ON"),
        Some("1"),
        Some("true"),
    ] {
        assert!(
            !playwright_cache::prefetch_enabled(off),
            "{off:?} must leave the prefetch off"
        );
    }
}

/// Acceptance 1: a registry answer naming a newer version leads to a prefetch. Playwright's dry run
/// of that version names the folders; the store lacks two, so the same image installs them, and
/// they go through the harvest (made readable first: the install leaves a file only its own user
/// can read) into the store beside the old ones, each with its manifest. The prefetch folder is
/// removed, and the next runner gets `chromium-1229` mounted read-only from the store (#357).
#[tokio::test]
async fn a_newer_version_is_prefetched_and_the_next_runner_mounts_it() -> Result<()> {
    let Some(directory) = stand_in("a_newer_version_is_prefetched_and_the_next_runner_mounts_it")?
    else {
        return Ok(());
    };
    let machine = bump(&directory).await?;

    let requests = machine.registry.requests();
    ensure!(
        requests.len() == 1 && requests[0].0 == "/playwright-core/latest",
        "the check must read the registry's latest playwright-core once: {requests:?}"
    );
    ensure!(
        !requests[0].1.is_empty(),
        "the registry request must carry a User-Agent"
    );
    let programs = machine
        .npx_runs()?
        .iter()
        .map(|run| after_image(run).map(<[String]>::to_vec))
        .collect::<Result<Vec<_>>>()?;
    let expected: Vec<Vec<String>> = [
        &[
            "--yes",
            "playwright@1.64.0",
            "install",
            "--dry-run",
            "chromium",
        ][..],
        &["--yes", "playwright@1.64.0", "install", "chromium"][..],
    ]
    .iter()
    .map(|args| args.iter().map(|arg| (*arg).to_owned()).collect())
    .collect();
    ensure!(
        programs == expected,
        "the check must run Playwright's dry run of 1.64.0, then its install, each as plain arguments: {programs:?}"
    );
    let mut all = STORE_1228.to_vec();
    all.extend(["chromium-1229", "chromium_headless_shell-1229"]);
    ensure!(
        names_in(&machine.store()) == store_listing(&all),
        "the store must hold the old set and the two prefetched browsers, each with its manifest: {:?}",
        names_in(&machine.store())
    );
    ensure!(
        names_in(&machine.prefetch_root()).is_empty(),
        "the prefetch folder must be removed after its harvest: {:?}",
        names_in(&machine.prefetch_root())
    );

    let entry = machine.store().join("chromium-1229");
    ensure!(
        fs::read_to_string(entry.join("bin/browser"))
            .ok()
            .as_deref()
            == Some("chromium-1229 installed by playwright@1.64.0\n"),
        "the store must hold the prefetched chromium-1229 as Playwright installed it"
    );
    ensure!(
        fs::read_link(entry.join("bin/browser-alias")).ok() == Some(PathBuf::from("browser")),
        "the prefetched install must be stored as Playwright wrote it (links kept as links)"
    );
    ensure!(
        entry.join(COMPLETE).is_file(),
        "the stored install must keep Playwright's {COMPLETE} marker"
    );
    let environment = new_environment()?;
    let prepared = machine.runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let started = machine.runtime.call(github_start(environment)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let mounted = read_only_entry_mounts(&directory)?;
    ensure!(
        mounted.get("chromium-1229").map(String::as_str) == entry.to_str(),
        "the next runner must get the prefetched chromium-1229 mounted read-only from {}: {mounted:?}",
        entry.display()
    );
    Ok(())
}

/// Operator rulings and "Container": both prefetch containers run from the remembered runner image,
/// never pulled, removed when they end, with every capability dropped, a non-root user, a memory
/// limit and network, and exactly one mount: a fresh child of `playwright-cache/prefetch/`,
/// read-write, named by `PLAYWRIGHT_BROWSERS_PATH`, the same for the dry run and the install. No
/// Docker socket, no other path of the state directory, no host variable passed through, no runner
/// label. Both carry one fixed `--name`, and a leftover of that name is removed before each run.
#[tokio::test]
async fn the_prefetch_container_is_hardened_and_sees_only_its_own_folder() -> Result<()> {
    let Some(directory) =
        stand_in("the_prefetch_container_is_hardened_and_sees_only_its_own_folder")?
    else {
        return Ok(());
    };
    let machine = bump(&directory).await?;
    let runs = machine.npx_runs()?;
    ensure!(
        runs.len() == 2,
        "the bump must start a dry-run container and an install container: {runs:?}"
    );
    let state = machine.state.display().to_string();
    let mut sources = BTreeSet::new();
    let mut names = BTreeSet::new();
    for run in &runs {
        let before_image = &run[..run.len() - after_image(run)?.len() - 1];
        let value = |flags: &[&str]| -> Vec<String> {
            let mut values = Vec::new();
            for (index, arg) in before_image.iter().enumerate() {
                for flag in flags {
                    if arg == flag {
                        if let Some(next) = before_image.get(index + 1) {
                            values.push(next.clone());
                        }
                    } else if let Some(rest) = arg.strip_prefix(&format!("{flag}=")) {
                        values.push(rest.to_owned());
                    }
                }
            }
            values
        };
        let has = |flag: &str| before_image.iter().any(|arg| arg == flag);
        ensure!(
            has("--rm"),
            "a prefetch container must be removed when it ends: {run:?}"
        );
        ensure!(
            value(&["--pull"]) == ["never"],
            "the runner image must never be pulled for a prefetch: {run:?}"
        );
        ensure!(
            value(&["--cap-drop"])
                .iter()
                .any(|cap| cap.eq_ignore_ascii_case("all"))
                && !before_image.iter().any(|arg| arg.starts_with("--cap-add"))
                && !has("--privileged"),
            "a prefetch container must drop every capability and add none: {run:?}"
        );
        let users = value(&["--user", "-u"]);
        ensure!(
            users.len() == 1
                && !["0", "root"].contains(&users[0].split(':').next().unwrap_or_default()),
            "a prefetch container must run as one explicit non-root user: {users:?}"
        );
        ensure!(
            value(&["--memory", "-m"])
                .iter()
                .any(|limit| !limit.is_empty()),
            "a prefetch container must have a memory limit: {run:?}"
        );
        ensure!(
            !value(&["--network", "--net"])
                .iter()
                .any(|network| network == "none" || network == "host"),
            "a prefetch container needs the network, and not the host's: {run:?}"
        );
        ensure!(
            !before_image.iter().any(|arg| arg.contains(RUNNER_LABEL)),
            "a prefetch container must not carry the runner label {RUNNER_LABEL}: {run:?}"
        );
        ensure!(
            value(&["-v", "--volume", "--volumes-from"]).is_empty() && !has("--env-file"),
            "a prefetch container gets no -v, --volumes-from or --env-file: {run:?}"
        );
        let variables = value(&["-e", "--env"]);
        ensure!(
            variables.iter().all(|variable| variable.contains('=')),
            "a prefetch container must get no variable passed through from the agent: {variables:?}"
        );
        let mounts = value(&["--mount"]);
        ensure!(
            mounts.len() == 1,
            "a prefetch container gets exactly one mount: {mounts:?}"
        );
        let mount = &mounts[0];
        let source = mount_field(mount, &["source", "src"]).unwrap_or_default();
        let target = mount_field(mount, &["target", "dst", "destination"]).unwrap_or_default();
        ensure!(
            mount_field(mount, &["type"]) == Some("bind")
                && Path::new(source).parent() == Some(machine.prefetch_root().as_path())
                && !mount.split(',').any(|field| {
                    field == "readonly" || field == "ro" || field == "readonly=true"
                }),
            "the one mount must be a read-write bind of a child of {}: {mount}",
            machine.prefetch_root().display()
        );
        ensure!(
            variables.contains(&format!("{VARIABLE}={target}")),
            "{VARIABLE} must name the mounted folder {target}: {variables:?}"
        );
        for arg in run {
            ensure!(
                !arg.contains("docker.sock"),
                "a prefetch container must never get the Docker socket: {run:?}"
            );
            ensure!(
                !arg.contains(&state) || arg == mount,
                "a prefetch container must see no path of the state directory but its own folder: {arg}"
            );
        }
        sources.insert(source.to_owned());
        let name = value(&["--name"]);
        ensure!(
            name.len() == 1,
            "a prefetch container must have a fixed --name: {run:?}"
        );
        names.insert(name[0].clone());
    }
    ensure!(
        sources.len() == 1,
        "the dry run and the install must mount the same fresh folder: {sources:?}"
    );
    ensure!(
        names.len() == 1,
        "the dry run and the install must carry the same fixed name: {names:?}"
    );
    let name = names.into_iter().next().unwrap_or_default();
    let calls = fs::read_to_string(directory.join("calls"))?;
    let mut removed = false;
    let mut runs_seen = 0;
    for call in calls.lines() {
        let call = call.strip_prefix("container ").unwrap_or(call);
        if call == format!("rm -f {name}") || call == format!("rm --force {name}") {
            removed = true;
        } else if call.starts_with("run ")
            && (call.contains(&format!("--name {name} "))
                || call.contains(&format!("--name={name} ")))
        {
            ensure!(
                removed,
                "a leftover container named {name} must be removed (docker rm -f) before each prefetch run:\n{calls}"
            );
            removed = false;
            runs_seen += 1;
        }
    }
    ensure!(runs_seen == 2, "both runs must be in the calls:\n{calls}");
    Ok(())
}

/// Acceptance 2: a version whose browsers (per the dry run) the store already has installs nothing:
/// one dry-run container, no install container, the store unchanged. The check's own folder is
/// removed, and so is a leftover of an earlier check (an agent stopped mid-install), whose
/// complete-looking install is never stored.
#[tokio::test]
async fn a_version_whose_browsers_the_store_has_installs_nothing() -> Result<()> {
    let Some(directory) = stand_in("a_version_whose_browsers_the_store_has_installs_nothing")?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1228)?;
    machine.registry.version("1.63.0");
    let leftover = machine.prefetch_root().join("left-by-a-stopped-agent");
    write_browser(&leftover, "chromium-1300")?;
    let manifests = |names: &[&str]| -> Result<Vec<std::time::SystemTime>> {
        names
            .iter()
            .map(|name| {
                Ok(fs::metadata(machine.store().join(format!("{name}.sha256")))?.modified()?)
            })
            .collect()
    };
    let before = manifests(&STORE_1228)?;

    round(&machine.prefetch()).await;

    let runs = machine.npx_runs()?;
    ensure!(
        runs.len() == 1 && is_dry_run(&runs[0]),
        "a version the store already has must start one dry-run container and no install: {runs:?}"
    );
    ensure!(
        names_in(&machine.store()) == store_listing(&STORE_1228)
            && manifests(&STORE_1228)? == before,
        "nothing may be stored or replaced: {:?}",
        names_in(&machine.store())
    );
    ensure!(
        names_in(&machine.prefetch_root()).is_empty(),
        "the check's folder and the leftover must be removed: {:?}",
        names_in(&machine.prefetch_root())
    );
    Ok(())
}

/// Design (a) "of the kinds the store already holds", and the `<kinds>` mapping:
/// `chromium` or `chromium_headless_shell` asks for `chromium`, `firefox` for `firefox`, `webkit`
/// for `webkit`, each once, as its own argument; `ffmpeg` and names outside the mapping add
/// nothing. With no kind to ask for, no container starts (a bare `playwright install` would
/// download every default browser).
#[tokio::test]
async fn the_kinds_asked_for_are_the_ones_the_store_holds() -> Result<()> {
    let Some(directory) = stand_in("the_kinds_asked_for_are_the_ones_the_store_holds")? else {
        return Ok(());
    };
    let machine = Machine::new(&directory).await?;
    machine.pins(&[
        ("chromium", "chromium-1228"),
        ("chromium", "chromium_headless_shell-1228"),
        ("chromium", "ffmpeg-1011"),
        ("firefox", "firefox-1500"),
        ("firefox", "ffmpeg-1011"),
        ("webkit", "webkit-2200"),
        ("webkit", "ffmpeg-1011"),
    ])?;
    machine.registry.version("1.63.0");
    let cases: [(&[&str], &[&str]); 6] = [
        (
            &[
                "chromium-1228",
                "chromium_headless_shell-1228",
                "ffmpeg-1011",
                "firefox-1500",
                "webkit-2200",
            ],
            &["chromium", "firefox", "webkit"],
        ),
        (&["chromium_headless_shell-1228"], &["chromium"]),
        (
            &["firefox-1500", "chromium_tip_of_tree-1300", "ffmpeg-1011"],
            &["firefox"],
        ),
        (&["ffmpeg-1011"], &[]),
        (&["chromium_tip_of_tree-1300", "ffmpeg-1011"], &[]),
        (&[], &[]),
    ];
    // A runner's Start makes the cache remember the runner image.
    machine.harvest(&[]).await?;
    for (store, expected) in cases {
        if machine.store().exists() {
            fs::remove_dir_all(machine.store())?;
        }
        if !store.is_empty() {
            machine.harvest(store).await?;
        }
        let before = machine.npx_runs()?.len();
        round(&machine.prefetch()).await;
        let runs: Vec<Vec<String>> = machine.npx_runs()?.split_off(before);
        if expected.is_empty() {
            ensure!(
                runs.is_empty(),
                "a store of {store:?} has no kind to ask for, so no container may start: {runs:?}"
            );
            continue;
        }
        ensure!(
            runs.first().is_some_and(|run| is_dry_run(run)),
            "a store of {store:?} must start a dry run: {runs:?}"
        );
        for run in &runs {
            let asked = kinds(run)?;
            let unique: BTreeSet<&String> = asked.iter().collect();
            let wanted: BTreeSet<String> = expected.iter().map(|kind| (*kind).to_owned()).collect();
            ensure!(
                unique.len() == asked.len()
                    && unique.into_iter().cloned().collect::<BTreeSet<_>>() == wanted,
                "a store of {store:?} must ask for exactly {expected:?}, each once: {asked:?}"
            );
        }
    }
    Ok(())
}

/// Acceptance 3 and Design (b): runner folders showing an incomplete `chromium-1229` the store
/// lacks trigger the check once, even with several runners showing it and over several rounds; a
/// second new revision triggers it once more. Between the start-time check and a sighting, no
/// round checks again (the next daily check is a day away), and folders the store has, or names
/// off Playwright's pattern, are no sighting.
#[tokio::test]
async fn a_new_revision_in_runner_folders_triggers_one_check() -> Result<()> {
    let Some(directory) = stand_in("a_new_revision_in_runner_folders_triggers_one_check")? else {
        return Ok(());
    };
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1228)?;
    machine.registry.version("1.63.0");
    let prefetch = machine.prefetch();

    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 1,
        "the start-time check must read the registry: {:?}",
        machine.registry.requests()
    );
    machine.runner_downloading(
        &["chromium-1228", "ffmpeg-1011"],
        "chromium_headless_shell-1228",
    )?;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 1,
        "a runner showing only what the store has must not trigger a check: {:?}",
        machine.registry.requests()
    );

    machine.runner_downloading(&STORE_1228, "chromium-1229")?;
    machine.runner_downloading(&["chromium-1228"], "chromium-1229")?;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 2,
        "a revision the store lacks, in a runner's folder, must trigger the check: {:?}",
        machine.registry.requests()
    );

    let third = machine.runner_downloading(&[], "chromium-1229")?;
    fs::create_dir_all(third.join("chromium-headless-shell-1240"))?;
    fs::write(third.join(".links"), "")?;
    round(&prefetch).await;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 2,
        "a revision already sighted must not trigger the check again, whatever the number of runners: {:?}",
        machine.registry.requests()
    );

    machine.runner_downloading(&[], "chromium-1230")?;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 3,
        "a second new revision must trigger the check once more: {:?}",
        machine.registry.requests()
    );
    ensure!(
        machine.npx_runs()?.iter().all(|run| is_dry_run(run)),
        "every check here finds nothing missing, so none installs"
    );
    Ok(())
}

/// Rules "One prefetch at a time per machine; a sighting during a prefetch does not start a
/// second": while one clone's check waits in its dry run, a runner shows a new revision and
/// another clone's round runs. Only the one check ever runs.
#[tokio::test]
async fn a_sighting_during_a_prefetch_does_not_start_a_second() -> Result<()> {
    let Some(directory) = stand_in("a_sighting_during_a_prefetch_does_not_start_a_second")? else {
        return Ok(());
    };
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1228)?;
    machine.registry.version("1.63.0");
    machine.set("dry-run-block", true)?;
    let first = machine.prefetch();
    let second = first.clone();

    let ((), during) = tokio::join!(round(&first), async {
        let started =
            until_exists(&directory.join("dry-run-started"), Duration::from_secs(10)).await;
        let sighted =
            started.and_then(|()| machine.runner_downloading(&["chromium-1228"], "chromium-1229"));
        let release = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = fs::write(directory.join("release"), "");
        };
        if sighted.is_ok() {
            tokio::join!(round(&second), release);
        } else {
            release.await;
        }
        sighted
    });
    during.context("the start-time check never reached its dry run")?;
    ensure!(
        machine.registry.reads() == 1 && machine.npx_runs()?.len() == 1,
        "a sighting during a running check must not start a second one: {} registry reads, {} prefetch containers",
        machine.registry.reads(),
        machine.npx_runs()?.len()
    );
    Ok(())
}

/// Acceptance 4, the registry: a failed read is logged as a `Playwright cache:` warning with the
/// reason, starts no container, and backs off: the next round, though the daily check is due again
/// (an interval of a millisecond), does not read the registry. Without a failure it would.
#[tokio::test]
async fn a_failed_registry_read_is_logged_and_backs_off() -> Result<()> {
    let Some(directory) = stand_in("a_failed_registry_read_is_logged_and_backs_off")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1228)?;
    machine.registry.version("1.63.0");
    let prefetch = machine
        .prefetch()
        .with_warm_interval(Duration::from_millis(1));

    round(&prefetch).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 2,
        "with the daily check due every millisecond, two good rounds must read the registry twice: {:?}",
        machine.registry.requests()
    );

    machine
        .registry
        .answer(500, "registry stand-in: internal error".to_owned());
    let containers = machine.npx_runs()?.len();
    tokio::time::sleep(Duration::from_millis(20)).await;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 3,
        "the third round must read the registry"
    );
    ensure!(
        machine.npx_runs()?.len() == containers,
        "a failed registry read must start no container"
    );
    let warnings = captured.warnings();
    ensure!(
        warnings.iter().any(|line| line.contains("500")),
        "a failed registry read must be logged as a Playwright cache: warning naming the reason (500): {warnings:?}\n{}",
        captured.lines()
    );

    machine.registry.version("1.63.0");
    tokio::time::sleep(Duration::from_millis(20)).await;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 3 && machine.npx_runs()?.len() == containers,
        "after a failure the check must back off: no read and no container in the next hour"
    );
    Ok(())
}

/// Acceptance 4, the install: an install that fails, having written a partial `chromium-1229` and a
/// complete-looking `chromium_headless_shell-1229`, stores nothing, leaves no prefetch folder, is
/// logged with the reason, and backs off. Runners are unaffected: the next Prepare and Start
/// succeed and get the store as it was.
#[tokio::test]
async fn a_failed_install_stores_nothing_and_backs_off() -> Result<()> {
    let Some(directory) = stand_in("a_failed_install_stores_nothing_and_backs_off")? else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1229)?;
    machine.registry.version("1.64.0");
    fs::write(directory.join("partial"), "chromium-1229\n")?;
    machine.set("install-fails", true)?;
    let prefetch = machine
        .prefetch()
        .with_warm_interval(Duration::from_millis(1));

    round(&prefetch).await;
    let runs = machine.npx_runs()?;
    ensure!(
        runs.len() == 2 && !is_dry_run(&runs[1]),
        "the check must have reached the install: {runs:?}"
    );
    ensure!(
        names_in(&machine.store()) == store_listing(&STORE_1228),
        "a failed install must store nothing, partial or not: {:?}",
        names_in(&machine.store())
    );
    ensure!(
        names_in(&machine.prefetch_root()).is_empty(),
        "a failed install's folder must be removed: {:?}",
        names_in(&machine.prefetch_root())
    );
    let warnings = captured.warnings();
    ensure!(
        warnings.iter().any(|line| line.contains("ENOSPC")),
        "a failed install must be logged as a Playwright cache: warning naming the reason: {warnings:?}\n{}",
        captured.lines()
    );

    tokio::time::sleep(Duration::from_millis(20)).await;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 1 && machine.npx_runs()?.len() == 2,
        "after a failed install the check must back off"
    );

    let environment = new_environment()?;
    let prepared = machine.runtime.call(github_prepare(environment)?).await;
    ensure!(
        is_succeeded(&prepared),
        "prepare after a failed prefetch: {prepared:?}"
    );
    let started = machine.runtime.call(github_start(environment)?).await;
    ensure!(
        is_succeeded(&started),
        "start after a failed prefetch: {started:?}"
    );
    let mounted = read_only_entry_mounts(&directory)?;
    ensure!(
        mounted.keys().map(String::as_str).collect::<Vec<_>>() == STORE_1228,
        "the runner must get the store as it was, each entry mounted read-only: {mounted:?}"
    );
    Ok(())
}

/// Review finding 1 (round 2): a dry run that fails, or whose output names no `<browser>-<revision>`
/// folder (a changed output format, `<system>`, a path that is not a browser folder), is a failure:
/// a warning, no install, and the back-off. It is never read as "the store has everything".
#[tokio::test]
async fn a_dry_run_that_fails_or_names_no_folder_installs_nothing_and_backs_off() -> Result<()> {
    let Some(directory) =
        stand_in("a_dry_run_that_fails_or_names_no_folder_installs_nothing_and_backs_off")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1229)?;
    machine.registry.version("1.64.0");
    let unparsable = "Chrome for Testing 153.0.8010.12 (playwright chromium v1229)\n  Located at:          /gridops-playwright/chromium-1229\n\n\
         Chrome Headless Shell 153.0.8010.12 (playwright chromium-headless-shell v1229)\n  Install location:    <system>\n\n\
         FFmpeg (playwright ffmpeg v1011)\n  Install location:    /gridops-playwright/chromium-1229/../../etc\n";
    for (case, file) in [
        ("names no folder", "dry-run-output"),
        ("fails", "dry-run-fails"),
    ] {
        if file == "dry-run-output" {
            fs::write(directory.join(file), unparsable)?;
        } else {
            machine.set(file, true)?;
        }
        let prefetch = machine
            .prefetch()
            .with_warm_interval(Duration::from_millis(1));
        let (reads, warned) = (machine.registry.reads(), captured.warnings().len());
        round(&prefetch).await;
        let runs = machine.npx_runs()?;
        ensure!(
            runs.iter().all(|run| is_dry_run(run)) && !runs.is_empty(),
            "a dry run that {case} must not be followed by an install: {runs:?}"
        );
        ensure!(
            machine.registry.reads() == reads + 1,
            "the check must read the registry"
        );
        ensure!(
            captured.warnings().len() > warned,
            "a dry run that {case} must be logged as a Playwright cache: warning:\n{}",
            captured.lines()
        );
        ensure!(
            names_in(&machine.store()) == store_listing(&STORE_1228)
                && names_in(&machine.prefetch_root()).is_empty(),
            "a dry run that {case} must store nothing and leave no prefetch folder"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        round(&prefetch).await;
        ensure!(
            machine.registry.reads() == reads + 1,
            "after a dry run that {case}, the check must back off"
        );
        machine.set(file, false)?;
    }
    Ok(())
}

/// Operator ruling "If none is present, log it and skip", as #335's reopened rule and Acceptance 7
/// read it: right after an agent start the cache knows no runner image, and the skipped start-time
/// check runs as soon as the agent learns one, at the first GitHub Prepare naming it. While it
/// waits, a round starts no container, looks for, pulls or runs no image, reads no registry and
/// warns nothing, and the rounds between them log the wait once, at info. Then the very next round
/// of the same prefetch (no new agent, no daily check due sooner, no hour waited) runs the dry run
/// in exactly the prepared image.
#[tokio::test]
async fn with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it()
-> Result<()> {
    let Some(directory) = stand_in(
        "with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it",
    )?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let machine = machine_with_no_image(&directory, &PINS_1229).await?;
    machine.registry.version("1.64.0");
    let prefetch = machine.prefetch();
    let calls_before = docker_calls(&directory)?.len();
    let logged_before = captured.lines().len();

    round(&prefetch).await;
    round(&prefetch).await;
    let waiting_log = captured
        .lines()
        .get(logged_before..)
        .unwrap_or_default()
        .to_owned();
    ensure!(
        machine.npx_runs()?.is_empty(),
        "with no runner image, no prefetch container may start: {:?}",
        machine.npx_runs()?
    );
    let waiting_calls = docker_calls(&directory)?.split_off(calls_before);
    ensure!(
        !waiting_calls.iter().any(|call| uses_an_image(call)),
        "while no runner image is known, a round must not look for, pull or run an image: {waiting_calls:?}"
    );
    ensure!(
        machine.registry.reads() == 0,
        "while no runner image is known, a round must not read the registry: {:?}",
        machine.registry.requests()
    );

    // The stand-in plays Playwright in the prepared image.
    fs::write(directory.join("image"), PREPARED_IMAGE)?;
    let environment = new_environment()?;
    let prepared = machine
        .runtime
        .call(prepare_request(
            environment,
            github_prepared_in(PREPARED_IMAGE)?,
        ))
        .await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let logged_before_check = captured.lines().len();
    round(&prefetch).await;
    let runs = machine.npx_runs()?;
    ensure!(
        runs.first()
            .is_some_and(|run| after_image_in(run, PREPARED_IMAGE)
                .is_ok_and(|args| args.iter().any(|arg| arg == "--dry-run"))),
        "the first round after a GitHub Prepare names the runner image must run the owed check's dry run in that image ({PREPARED_IMAGE}): {runs:?}\n{}",
        captured.lines()
    );
    ensure!(
        runs.iter()
            .all(|run| after_image_in(run, PREPARED_IMAGE).is_ok()),
        "every prefetch container of the check must be of the prepared image: {runs:?}"
    );
    ensure!(
        machine.registry.reads() == 1,
        "the owed check must read the registry once: {:?}",
        machine.registry.requests()
    );
    let check_log = captured
        .lines()
        .get(logged_before_check..)
        .unwrap_or_default()
        .to_owned();
    ensure!(
        check_log
            .lines()
            .any(|line| line.contains("prefetch check (") && line.contains("image")),
        "the check must say it runs because the runner image is now known:\n{check_log}"
    );

    let warned: Vec<&str> = waiting_log
        .lines()
        .filter(|line| line.contains(" WARN "))
        .collect();
    ensure!(
        warned.is_empty(),
        "waiting for the runner image is no failure, so it warns nothing: {warned:?}"
    );
    let told: Vec<&str> = waiting_log
        .lines()
        .filter(|line| {
            line.contains(" INFO ") && line.contains("Playwright cache:") && line.contains("image")
        })
        .collect();
    ensure!(
        told.len() == 1,
        "the wait for the runner image must be logged once, as one info line, however many rounds wait: {told:?}\n{waiting_log}"
    );
    Ok(())
}

/// Rule "a failed check backs off an hour", after the wait for an image: the wait itself sets no
/// back-off (the first round after the Prepare reads the registry), and a real failure of the owed
/// check still does. A runner downloading a revision the store lacks, which would start a check at
/// once outside the back-off, starts none in the hour.
#[tokio::test]
async fn after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour() -> Result<()> {
    let Some(directory) =
        stand_in("after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour")?
    else {
        return Ok(());
    };
    let captured = Captured::start()?;
    let machine = machine_with_no_image(&directory, &PINS_1229).await?;
    machine
        .registry
        .answer(500, "registry stand-in: internal error".to_owned());
    let prefetch = machine.prefetch();

    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 0,
        "while no runner image is known, a round must not read the registry"
    );
    let prepared = machine
        .runtime
        .call(github_prepare(new_environment()?)?)
        .await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 1,
        "the first round after a GitHub Prepare names the image must run the owed check: {:?}",
        machine.registry.requests()
    );
    let warnings = captured.warnings();
    ensure!(
        warnings.iter().any(|line| line.contains("500")),
        "the owed check's failed registry read must be logged as a Playwright cache: warning naming the reason (500): {warnings:?}"
    );

    machine.registry.version("1.64.0");
    machine.runner_downloading(&["chromium-1228"], "chromium-1229")?;
    round(&prefetch).await;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 1 && machine.npx_runs()?.is_empty(),
        "a failure of the check owed since the wait must back off an hour like any other: a sighting in that hour starts no check ({} registry reads, {} prefetch containers)",
        machine.registry.reads(),
        machine.npx_runs()?.len()
    );
    Ok(())
}

/// Requirement "GitLab targets: unchanged": a GitLab Prepare (one that succeeds: it shares the
/// socket) does not make its image the runner image, so no check follows, and the start-time check
/// stays owed: the first GitHub Prepare after it still makes the next round run it.
#[tokio::test]
async fn a_gitlab_prepare_does_not_make_the_runner_image_known() -> Result<()> {
    let Some(directory) = stand_in("a_gitlab_prepare_does_not_make_the_runner_image_known")? else {
        return Ok(());
    };
    let machine = machine_with_no_image(&directory, &PINS_1228).await?;
    machine.registry.version("1.63.0");
    let prefetch = machine.prefetch();

    round(&prefetch).await;
    let gitlab = machine
        .runtime
        .call(prepare_request(new_environment()?, gitlab_prepared()?))
        .await;
    ensure!(
        is_succeeded(&gitlab),
        "the GitLab Prepare must succeed, or this tests its refusal: {gitlab:?}"
    );
    round(&prefetch).await;
    ensure!(
        machine.npx_runs()?.is_empty() && machine.registry.reads() == 0,
        "a GitLab Prepare must not make a runner image known: no check may follow ({} registry reads, prefetch containers {:?})",
        machine.registry.reads(),
        machine.npx_runs()?
    );

    let github = machine
        .runtime
        .call(github_prepare(new_environment()?)?)
        .await;
    ensure!(is_succeeded(&github), "prepare: {github:?}");
    round(&prefetch).await;
    ensure!(
        machine
            .npx_runs()?
            .first()
            .is_some_and(|run| is_dry_run(run)),
        "the check stays owed through a GitLab Prepare: the first round after a GitHub Prepare must run its dry run in {IMAGE}: {:?}",
        machine.npx_runs()?
    );
    Ok(())
}

/// Rulings: the version from the network is validated (semver characters only) before it goes
/// into a container's arguments, and the registry's body is bounded. A good answer starts the dry
/// run; an unsafe, malformed or oversized one starts no container.
#[tokio::test]
async fn an_unsafe_or_oversized_registry_answer_starts_no_container() -> Result<()> {
    let Some(directory) = stand_in("an_unsafe_or_oversized_registry_answer_starts_no_container")?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1228)?;

    machine.registry.version("1.63.0");
    round(&machine.prefetch()).await;
    ensure!(
        machine
            .npx_runs()?
            .iter()
            .any(|run| run.iter().any(|arg| arg == "playwright@1.63.0")),
        "a good answer must start the dry run of that version: {:?}",
        machine.npx_runs()?
    );

    let mut answers: Vec<(&str, String)> = [
        "1.64.0; touch /pwned",
        "1.64.0 chromium",
        "$(id)",
        "1.64.0\nfirefox",
        "--registry=http://evil.example",
        "",
    ]
    .iter()
    .map(|version| (*version, json!({"version": version}).to_string()))
    .collect();
    answers.extend([
        ("a number", json!({"version": 164}).to_string()),
        ("no version", json!({"name": "playwright-core"}).to_string()),
        ("not JSON", "<html>rate limited</html>".to_owned()),
        (
            "32 MiB",
            json!({"version": "1.64.0", "readme": "x".repeat(32 * 1024 * 1024)}).to_string(),
        ),
    ]);
    for (case, body) in answers {
        machine.registry.answer(200, body);
        let before = machine.npx_runs()?.len();
        round(&machine.prefetch()).await;
        ensure!(
            machine.npx_runs()?.len() == before,
            "a registry answer of {case:?} must start no container: {:?}",
            &machine.npx_runs()?[before..]
        );
    }
    Ok(())
}

/// #357: an entry evicted while a runner mounts it leaves an empty mount point named after it in
/// that runner's own folder. That is no download, so it triggers no check while the eviction waits
/// in `evicted/`; once the eviction is gone, the same folder is a sighting like any other, which
/// shows it is the evicted name that held it back.
#[tokio::test]
async fn a_mount_point_of_an_evicted_entry_triggers_no_check() -> Result<()> {
    let Some(directory) = stand_in("a_mount_point_of_an_evicted_entry_triggers_no_check")? else {
        return Ok(());
    };
    let machine = Machine::new(&directory).await?;
    machine.harvest(&STORE_1228).await?;
    machine.pins(&PINS_1228)?;
    machine.registry.version("1.63.0");
    let prefetch = machine.prefetch();
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 1,
        "the start-time check must read the registry: {:?}",
        machine.registry.requests()
    );

    let evicted = machine.state.join("playwright-cache").join("evicted");
    write_browser(&evicted, "chromium-1229-0123456789abcdef0123456789abcdef")?;
    let folder = machine.runners_root().join(new_environment()?.to_string());
    fs::create_dir_all(folder.join("chromium-1229"))?;
    round(&prefetch).await;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 1,
        "the mount point of an entry waiting in evicted/ must not read as a download: {:?}",
        machine.registry.requests()
    );

    fs::remove_dir_all(&evicted)?;
    round(&prefetch).await;
    ensure!(
        machine.registry.reads() == 2,
        "with no eviction of that name, the same folder is a revision the store lacks: {:?}",
        machine.registry.requests()
    );
    Ok(())
}
