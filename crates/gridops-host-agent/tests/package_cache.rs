//! The shared host package cache (#298): a `<state dir>/package-cache` that every GitHub runner
//! container gets at `/gridops-cache`, with `npm_config_cache`, `CARGO_HOME` and
//! `GRIDOPS_HOST_CACHE` pointing its jobs at it, and an hourly check that empties it when it is
//! over its limit and no runner runs. Then its integrity pass (#300): Cargo crates checked against
//! the checksums in Cargo's own index cache, `npm cache verify`, and a Start that cuts the verify
//! short.
//!
//! The Docker side is driven against a stand-in `docker` CLI (its own here, so this file merges
//! cleanly with #297's changes to `tests/docker_runtime.rs`). The stand-in records every call,
//! the `docker create` arguments, and whether the cache's folders existed when the container was
//! created; it answers `ps` from a file the test writes, and it plays three throwaway containers:
//! the one that empties a folder (`run … <folder>:/w … find /w -mindepth 1 -delete`), by emptying
//! that folder; the one that deletes the integrity pass's evictions (`run … --mount …` with the
//! paths after `--`), by deleting those paths inside its mount (both only inside the test's state
//! directory); and the `npm cache verify` container (`run … --name gridops-npm-verify-…`), which
//! runs until it ends by itself or until `rm -f` names it.

use std::{
    fmt::Write as _,
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, PoisonError, mpsc},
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
                AgentOperation, ExecutionConfiguration, GitlabRunnerMaterial, PrepareEnvironment,
                PreparedWorkload, RunnerMode, StartRunner,
            },
            outcomes::FailureCode,
            primitives::{ImageReference, WireTimestamp},
        },
    },
    provisioning::GITLAB_READY_MARKER,
};
use gridops_host_agent::{
    docker::{self, DockerRuntime},
    helper::{Bootstrap, HelperRequest, HelperResponse, RuntimeHelper},
    package_cache::{
        self, PackageCache,
        cargo::{self, Eviction, Reason},
        composer,
    },
};
use serde_json::json;
use sha2::{Digest as _, Sha256};

/// The runner image every Start here names.
const IMAGE: &str = "registry.example/pl-runner:pinned";
const SOCKET: &str = "/var/run/docker.sock";
/// Where the runner sees the cache.
const MOUNT_POINT: &str = "/gridops-cache";
/// What the default limit (30 GB) comes to; any limit far above the test's files will do.
const PLENTY: u64 = 30 * 1024 * 1024 * 1024;
const STAND_IN_VAR: &str = "STAND_IN_PACKAGE_CACHE_DOCKER";
/// The label every runner container of the agent carries, and no throwaway container may.
const RUNNER_LABEL: &str = "io.gridops.fleet.environment";

/// A `docker` CLI for one runner container. Files beside it: `calls` (every call, one line),
/// `create-args` (the last `docker create`, NUL-separated), `cache-at-create` (`ready` or
/// `missing` for each `--mount` source, by whether its `npm/` and `cargo/` existed at that
/// create), `run-args` (the last `docker run`, NUL-separated), `ps-output` (what `ps` prints),
/// `marker` (what `logs` prints), `state-dir` (the only tree `run` may empty or delete in) and
/// `unsupported`.
///
/// For the integrity pass (#300):
/// - `ps` counts its calls in `ps-count`, runs `ps-hook` when the test wrote one, and when
///   `ps-hold-at` holds the number of this call, creates `ps-holding` and takes 2 s to answer.
/// - A `run` named `gridops-npm-verify-…` records its arguments in `npm-run-args` and its name in
///   `npm-runs`, creates `npm-running`, and then, by `npm-mode`: `fail` fails at once with npm's
///   stderr; `wait` runs up to 20 s and `quick` (the default) up to 0.5 s, ending early, with
///   status 137, once an `rm` (or `kill`/`stop`) names it. `npm-ended` says how it ended: `self`
///   or `removed`. It runs attached, as `docker run` does without `--detach`.
/// - Any other `run` without a `/w` folder is the deletion container: it records its arguments in
///   `delete-run-args` and one line in `delete-runs`, and deletes each path after the last `--`
///   inside the source of its `--mount`: an absolute path under the mount's target, or a relative
///   one against `--workdir`, which must be the target or inside it. A path with `..` or outside
///   the mount, or a mount outside the state directory, is refused.
const STAND_IN: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "$*" >> "$d/calls"
cmd=$1; shift
if [ "$cmd" = container ]; then cmd=$1; shift; fi
source_of() { printf '%s\n' "$1" | tr ',' '\n' | sed -n -e 's/^source=//p' -e 's/^src=//p'; }
target_of() { printf '%s\n' "$1" | tr ',' '\n' | sed -n -e 's/^target=//p' -e 's/^dst=//p' -e 's/^destination=//p'; }
refuse() { echo "stand-in docker: $*" >&2; exit 1; }
mount_arg() {
  case ",$1," in
    *,target=/w,*|*,dst=/w,*|*,destination=/w,*) src=$(source_of "$1") ;;
    *) mnt=$(source_of "$1"); tgt=$(target_of "$1") ;;
  esac
}
case "$cmd" in
  version) echo linux/amd64 ;;
  info) echo stand-in-engine ;;
  pull|image) exit 0 ;;
  inspect)
    case "$*" in
      *'{{.Id}}'*) echo "Error: No such object: ${!#}" >&2; exit 1 ;;
      *State.Status*) echo "running 0" ;;
      *State.Running*) echo true ;;
      *State.ExitCode*) echo 0 ;;
      *) echo "Error: No such object: ${!#}" >&2; exit 1 ;;
    esac ;;
  create)
    printf '%s\0' "$@" > "$d/create-args"
    : > "$d/cache-at-create"
    prev=
    for a in "$@"; do
      if [ "$prev" = --mount ]; then
        src=$(source_of "$a")
        if [ -n "$src" ]; then
          if [ -d "$src/npm" ] && [ -d "$src/cargo" ]; then echo ready; else echo missing; fi >> "$d/cache-at-create"
        fi
      fi
      prev=$a
    done
    echo fake-container-id ;;
  start) cat > /dev/null ;;
  logs) cat "$d/marker" 2>/dev/null ;;
  rm|kill|stop)
    for a in "$@"; do
      case "$a" in gridops-npm-verify-*) : > "$d/removed-$a" ;; esac
    done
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
    n=$(( $(cat "$d/ps-count" 2>/dev/null || echo 0) + 1 ))
    echo "$n" > "$d/ps-count"
    if [ -x "$d/ps-hook" ]; then "$d/ps-hook"; fi
    if [ "$(cat "$d/ps-hold-at" 2>/dev/null)" = "$n" ]; then : > "$d/ps-holding"; sleep 2; fi
    cat "$d/ps-output" 2>/dev/null ;;
  run)
    printf '%s\0' "$@" > "$d/run-args"
    state=$(cat "$d/state-dir")
    prev=; src=; mnt=; tgt=; name=; wd=; seen=; paths=()
    for a in "$@"; do
      case "$prev" in
        -v|--volume) case "$a" in *:/w|*:/w:*) src=${a%%:/w*} ;; esac ;;
        --mount) mount_arg "$a" ;;
        --name) name=$a ;;
        -w|--workdir) wd=$a ;;
      esac
      case "$a" in
        --mount=*) mount_arg "${a#--mount=}" ;;
        --name=*) name=${a#--name=} ;;
        --workdir=*) wd=${a#--workdir=} ;;
      esac
      if [ "$a" = -- ]; then
        paths=(); seen=1
      elif [ -n "$seen" ]; then
        paths+=("$a")
      fi
      prev=$a
    done
    case "$name" in
      gridops-npm-verify-*)
        printf '%s\0' "$@" > "$d/npm-run-args"
        printf '%s\n' "$name" >> "$d/npm-runs"
        rm -f "$d/removed-$name" "$d/npm-ended"
        : > "$d/npm-running"
        mode=$(cat "$d/npm-mode" 2>/dev/null)
        if [ "$mode" = fail ]; then
          echo self > "$d/npm-ended"
          printf 'npm warn cache verifying\nnpm error code EACCES\nnpm error verify broke on /c/npm/_cacache\n' >&2
          exit 1
        fi
        if [ "$mode" = wait ]; then ticks=400; else ticks=10; fi
        while [ "$ticks" -gt 0 ]; do
          if [ -e "$d/removed-$name" ]; then echo removed > "$d/npm-ended"; exit 137; fi
          sleep 0.05; ticks=$((ticks - 1))
        done
        echo self > "$d/npm-ended"
        echo 'Cache verified and compressed'
        exit 0 ;;
    esac
    if [ -n "$src" ]; then
      case "$src" in
        "$state"/?*) chmod -R u+w "$src" && find "$src" -mindepth 1 -delete ;;
        *) refuse "refusing to empty '$src'" ;;
      esac
      exit 0
    fi
    printf '%s\0' "$@" > "$d/delete-run-args"
    echo deleted >> "$d/delete-runs"
    case "$mnt" in "$state"/?*) ;; *) refuse "refusing to delete inside '$mnt'" ;; esac
    [ -n "$seen" ] || refuse "no paths after --"
    for p in "${paths[@]}"; do
      case "$p" in
        "$tgt"/?*) rel=${p#"$tgt"/} ;;
        /*) refuse "path outside the mount $tgt: $p" ;;
        *)
          case "$wd" in
            "$tgt") rel=$p ;;
            "$tgt"/?*) rel=${wd#"$tgt"/}/$p ;;
            *) refuse "relative path $p with the working directory '$wd', outside the mount $tgt" ;;
          esac ;;
      esac
      case "/$rel/" in */../*|*/./*|*//*) refuse "unsafe path $p" ;; esac
      rm -rf -- "${mnt:?}/$rel"
    done ;;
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
        .prefix("gridops-package-cache-")
        .tempdir()?;
    let directory = directory_temp.path().to_path_buf();
    let script = directory.join("docker");
    fs::write(&script, STAND_IN)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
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

/// Gives the owner write access to every folder under `path`, so a test that made one read-only
/// can still be cleaned up.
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

fn prepared(target: CiTarget, docker_socket: bool) -> Result<PrepareEnvironment> {
    Ok(PrepareEnvironment {
        execution_profile_id: ProfileId::try_new(uuid::Uuid::new_v4())?,
        profile_revision: Revision::new(1)?,
        workload: PreparedWorkload::CiRunner,
        target,
        runtime_kind: RuntimeKind::Docker,
        execution_os: ExecutionOs::Linux,
        architecture: Architecture::X64,
        mode: RunnerMode::Ephemeral,
        image: ImageReference::try_from(IMAGE.to_owned())?,
        labels: Vec::new(),
        configuration: ExecutionConfiguration {
            requires_docker_socket: docker_socket,
            ..ExecutionConfiguration::default()
        },
        resource_request: ResourceRequest::new(1_000, 1_024, 0)?,
        allocation_ids: Vec::new(),
    })
}

fn start_request(prepared: PrepareEnvironment, bootstrap: String) -> Result<HelperRequest> {
    let environment = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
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
        docker_socket: prepared.configuration.requires_docker_socket,
        prepared: Some(prepared),
        bootstrap: Some(Bootstrap(bootstrap)),
        operation: AgentOperation::StartRunner(start),
    })
}

/// An ephemeral GitHub runner that does not share the Docker socket.
fn github_start() -> Result<HelperRequest> {
    start_request(
        prepared(
            CiTarget::GithubRepository {
                installation_id: ExternalId::new(1)?,
                repository_id: ExternalId::new(1)?,
            },
            false,
        )?,
        json!({"kind": "github_jit", "jit_config": "jit-token"}).to_string(),
    )
}

/// A GitLab runner (which always shares the socket).
fn gitlab_start() -> Result<HelperRequest> {
    start_request(
        prepared(
            CiTarget::GitlabProject {
                connection_id: GitlabConnectionId::new("gitlab-connection-1")?,
                project_id: ExternalId::new(42)?,
            },
            true,
        )?,
        serde_json::to_string(&GitlabRunnerMaterial::GitlabRunner {
            token: "glrt-fleet-test-token-0001".to_owned(),
            url: "https://gitlab.example.com".to_owned(),
            wait_timeout_seconds: 600,
        })?,
    )
}

/// The last `docker create`'s arguments, then forgets them, so a Start that creates nothing is
/// told apart from the one before it.
fn take_created(directory: &Path) -> Vec<String> {
    let args = fs::read(directory.join("create-args"))
        .map(|bytes| {
            bytes
                .split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect()
        })
        .unwrap_or_default();
    let _ = fs::remove_file(directory.join("create-args"));
    args
}

fn docker_runs(directory: &Path) -> usize {
    fs::read_to_string(directory.join("calls"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("run ") || line.starts_with("container run "))
        .count()
}

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::metadata(path)
        .with_context(|| format!("{} is missing", path.display()))?
        .permissions()
        .mode()
        & 0o777)
}

fn is_succeeded(response: &HelperResponse) -> bool {
    matches!(response, HelperResponse::Succeeded { .. })
}

fn is_configuration_refusal(response: &HelperResponse) -> bool {
    matches!(
        response,
        HelperResponse::Failed {
            code: FailureCode::Configuration,
            retryable: false,
            ..
        }
    )
}

/// The `key=value` fields of a `--mount` value.
fn mount_fields(value: &str) -> Vec<(&str, &str)> {
    value
        .split(',')
        .map(|field| field.split_once('=').unwrap_or((field, "")))
        .collect()
}

fn mount_field<'a>(fields: &[(&str, &'a str)], keys: &[&str]) -> Option<&'a str> {
    fields
        .iter()
        .find(|(key, _)| keys.contains(key))
        .map(|(_, value)| *value)
}

/// Whether the argument pair `flag value` is one the package cache adds.
fn is_cache_pair(flag: &str, value: &str) -> bool {
    match flag {
        "-e" | "--env" => [
            "npm_config_cache=",
            "CARGO_HOME=",
            "GRIDOPS_HOST_CACHE=",
            "npm_config_fetch_",
            "npm_config_logs_max=",
            "COMPOSER_CACHE_",
        ]
        .iter()
        .any(|name| value.starts_with(name)),
        "--mount" | "-v" | "--volume" => {
            value.contains(MOUNT_POINT) || value.contains("package-cache")
        }
        _ => false,
    }
}

/// The host path a runner sees as the value of the `-e name=…` variable in `args`, through the
/// `--mount` that holds it.
fn host_path(args: &[String], name: &str) -> Result<PathBuf> {
    let prefix = format!("{name}=");
    let value = args
        .windows(2)
        .find_map(|pair| {
            (pair[0] == "-e" || pair[0] == "--env")
                .then(|| pair[1].strip_prefix(&prefix))
                .flatten()
        })
        .with_context(|| format!("the cache gives a runner no {name}: {args:?}"))?;
    args.windows(2)
        .filter(|pair| pair[0] == "--mount")
        .find_map(|pair| {
            let fields = mount_fields(&pair[1]);
            let source = mount_field(&fields, &["source", "src"])?;
            let target = mount_field(&fields, &["target", "destination", "dst"])?;
            let rest = value.strip_prefix(target)?;
            let rest = rest.strip_prefix('/').unwrap_or(rest);
            Some(Path::new(source).join(rest))
        })
        .with_context(|| format!("no --mount holds {name}={value}: {args:?}"))
}

/// AC1 and the brief's "unset or anything else: off": only the exact value `on` turns the cache
/// on, so a typo or another spelling leaves runner containers exactly as they were.
#[test]
fn only_the_exact_value_on_turns_the_package_cache_on() {
    assert!(package_cache::enabled(Some("on")));
    for off in [
        None,
        Some(""),
        Some("off"),
        Some("ON"),
        Some("On"),
        Some(" on"),
        Some("on "),
        Some("1"),
        Some("true"),
        Some("yes"),
    ] {
        assert!(
            !package_cache::enabled(off),
            "{off:?} must leave the cache off"
        );
    }
}

/// AC4's decision, over a fake `docker ps -q` listing: empty only when the cache is over the limit
/// and the listing names no running runner container.
#[test]
fn the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs() {
    const MAX: u64 = 1_000;
    let idle = "";
    let busy = "4f2a9c1d0b7e\n";
    let two_busy = "4f2a9c1d0b7e\n9e8d7c6b5a41\n";
    // Over the limit, nothing running: empty.
    assert!(package_cache::should_empty(MAX + 1, MAX, idle));
    assert!(package_cache::should_empty(u64::MAX, MAX, idle));
    // Blank lines name no container.
    assert!(package_cache::should_empty(MAX + 1, MAX, "\n  \n"));
    // At or under the limit: never.
    assert!(!package_cache::should_empty(MAX, MAX, idle));
    assert!(!package_cache::should_empty(0, MAX, idle));
    // A runner running: never, however full.
    assert!(!package_cache::should_empty(MAX + 1, MAX, busy));
    assert!(!package_cache::should_empty(u64::MAX, MAX, two_busy));
    assert!(!package_cache::should_empty(MAX, MAX, busy));
}

/// AC1 and AC2: a runtime without the cache creates a GitHub runner with none of it; with the
/// cache, the same Start gets exactly one read-write bind mount of `<state dir>/package-cache` at
/// `/gridops-cache` and the three variables, all before the image, and nothing else changes. The
/// folders exist by the time the container is created.
#[tokio::test]
async fn a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else() -> Result<()>
{
    let Some(directory) =
        stand_in("a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let root = state.join("package-cache");
    let request = github_start()?;

    let plain = DockerRuntime::new(None, None).call(request.clone()).await;
    ensure!(is_succeeded(&plain), "plain start: {plain:?}");
    let plain = take_created(&directory);
    ensure!(!plain.is_empty(), "the plain start created no container");
    for forbidden in [
        MOUNT_POINT,
        "package-cache",
        "npm_config_",
        "CARGO_HOME",
        "GRIDOPS_HOST_CACHE",
    ] {
        ensure!(
            !plain.iter().any(|arg| arg.contains(forbidden)),
            "a runtime without the package cache passed {forbidden}: {plain:?}"
        );
    }
    ensure!(
        !root.exists(),
        "a runtime without the package cache created {}",
        root.display()
    );

    let cached = DockerRuntime::new(None, None)
        .with_package_cache(PackageCache::new(state.clone(), PLENTY))
        .call(request)
        .await;
    ensure!(is_succeeded(&cached), "cached start: {cached:?}");
    let cached = take_created(&directory);
    let image_at = cached
        .iter()
        .position(|arg| arg == IMAGE)
        .with_context(|| format!("no image in {cached:?}"))?;

    let mut rest = Vec::new();
    let mut variables = Vec::new();
    let mut mounts = Vec::new();
    let mut index = 0;
    while index < cached.len() {
        let flag = &cached[index];
        match cached.get(index + 1) {
            Some(value) if index < image_at && is_cache_pair(flag, value) => {
                if flag == "--mount" {
                    mounts.push(value.clone());
                } else if flag == "-e" || flag == "--env" {
                    variables.push(value.clone());
                } else {
                    // A `-v` would let the daemon create a missing source as root.
                    anyhow::bail!("the cache must be mounted with --mount, not {flag} {value}");
                }
                index += 2;
            }
            _ => {
                rest.push(flag.clone());
                index += 1;
            }
        }
    }
    ensure!(
        rest == plain,
        "the package cache changed more than its own arguments (or put them after the image)\nplain:  {plain:?}\ncached: {cached:?}"
    );
    variables.sort();
    ensure!(
        variables
            == [
                "CARGO_HOME=/gridops-cache/cargo",
                "COMPOSER_CACHE_FILES_DIR=/gridops-cache/composer/files",
                "COMPOSER_CACHE_REPO_DIR=/gridops-cache/composer/repo",
                "GRIDOPS_HOST_CACHE=on",
                "npm_config_cache=/gridops-cache/npm",
                "npm_config_fetch_retries=4",
                "npm_config_fetch_retry_maxtimeout=20000",
                "npm_config_fetch_retry_mintimeout=2000",
                "npm_config_fetch_timeout=60000",
                "npm_config_logs_max=200",
            ],
        "the runner must get exactly the cache's variables, npm's network and log settings (#384) among them: {variables:?}"
    );
    ensure!(
        mounts.len() == 1,
        "the runner must get exactly one cache mount: {mounts:?}"
    );
    let fields = mount_fields(&mounts[0]);
    ensure!(
        mount_field(&fields, &["type"]) == Some("bind")
            && mount_field(&fields, &["source", "src"]) == root.to_str()
            && mount_field(&fields, &["target", "destination", "dst"]) == Some(MOUNT_POINT)
            && !fields
                .iter()
                .any(|(key, _)| *key == "readonly" || *key == "ro"),
        "the cache must be a read-write bind mount of {} at {MOUNT_POINT}: {}",
        root.display(),
        mounts[0]
    );
    let at_create = fs::read_to_string(directory.join("cache-at-create"))?;
    ensure!(
        at_create.trim() == "ready",
        "npm/ and cargo/ must exist before the runner is created: {at_create:?}"
    );
    for (name, folder) in [
        ("npm_config_cache", "npm"),
        ("CARGO_HOME", "cargo"),
        ("COMPOSER_CACHE_FILES_DIR", "composer/files"),
        ("COMPOSER_CACHE_REPO_DIR", "composer/repo"),
    ] {
        ensure!(
            host_path(&cached, name)? == root.join(folder),
            "{name} must be the cache's {folder}/ folder"
        );
    }
    Ok(())
}

/// AC2: a GitLab runner never gets the package cache, even from a runtime that has it.
#[tokio::test]
async fn a_gitlab_runner_never_gets_the_package_cache() -> Result<()> {
    let Some(directory) = stand_in("a_gitlab_runner_never_gets_the_package_cache")? else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let response = DockerRuntime::new(None, Some(SOCKET.to_owned()))
        .with_package_cache(PackageCache::new(state.clone(), PLENTY))
        .call(gitlab_start()?)
        .await;
    ensure!(is_succeeded(&response), "gitlab start: {response:?}");
    let created = take_created(&directory);
    ensure!(!created.is_empty(), "the GitLab start created no container");
    for forbidden in [
        MOUNT_POINT,
        "package-cache",
        "npm_config_",
        "CARGO_HOME",
        "GRIDOPS_HOST_CACHE",
    ] {
        ensure!(
            !created.iter().any(|arg| arg.contains(forbidden)),
            "a GitLab runner got {forbidden}: {created:?}"
        );
    }
    Ok(())
}

/// AC3: every cached Start creates the cache's folders when they are missing (mode 0755) and keeps
/// what is in them; a missing or unwritable state directory refuses the Start as a configuration
/// error, creates nothing, and no runner is created without its cache.
#[tokio::test]
async fn a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir()
-> Result<()> {
    let Some(directory) =
        stand_in("a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let root = state.join("package-cache");
    let runtime =
        DockerRuntime::new(None, None).with_package_cache(PackageCache::new(state.clone(), PLENTY));

    // Nothing there yet.
    let first = runtime.call(github_start()?).await;
    ensure!(is_succeeded(&first), "first start: {first:?}");
    ensure!(!take_created(&directory).is_empty(), "no container created");
    for folder in [
        root.clone(),
        root.join("npm"),
        root.join("cargo"),
        root.join("composer"),
        root.join("composer/files"),
        root.join("composer/repo"),
    ] {
        ensure!(
            mode(&folder)? == 0o755,
            "{} must be a folder with mode 0755, is {:o}",
            folder.display(),
            mode(&folder)?
        );
    }

    // A folder removed while the agent runs comes back; a file a job left stays.
    fs::remove_dir(root.join("npm"))?;
    fs::create_dir_all(root.join("cargo/registry"))?;
    fs::write(root.join("cargo/registry/kept"), "a job's download")?;
    let second = runtime.call(github_start()?).await;
    ensure!(is_succeeded(&second), "second start: {second:?}");
    ensure!(!take_created(&directory).is_empty(), "no container created");
    ensure!(
        mode(&root.join("npm"))? == 0o755,
        "the removed npm/ was not recreated with mode 0755"
    );
    ensure!(
        fs::read_to_string(root.join("cargo/registry/kept"))? == "a job's download",
        "a Start must not touch what the cache holds"
    );
    let at_create = fs::read_to_string(directory.join("cache-at-create"))?;
    ensure!(
        at_create.trim() == "ready",
        "npm/ and cargo/ must exist before the runner is created: {at_create:?}"
    );

    // A state directory that is missing.
    let missing = directory.join("no-such-state");
    let refused = DockerRuntime::new(None, None)
        .with_package_cache(PackageCache::new(missing.clone(), PLENTY))
        .call(github_start()?)
        .await;
    ensure!(
        is_configuration_refusal(&refused),
        "a missing state directory must refuse the Start as a configuration error: {refused:?}"
    );
    ensure!(
        take_created(&directory).is_empty(),
        "a runner was created without its cache"
    );
    ensure!(
        !missing.exists(),
        "the Start created the missing state directory {}",
        missing.display()
    );

    // A state directory the agent may not write.
    let locked = directory.join("locked-state");
    fs::create_dir(&locked)?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))?;
    let probe = locked.join("probe");
    if fs::create_dir(&probe).is_ok() {
        // Root writes anyway, so there is no unwritable folder to test with.
        fs::remove_dir(&probe)?;
        eprintln!("running as root: the unwritable state directory case is skipped");
    } else {
        let refused = DockerRuntime::new(None, None)
            .with_package_cache(PackageCache::new(locked.clone(), PLENTY))
            .call(github_start()?)
            .await;
        ensure!(
            is_configuration_refusal(&refused),
            "an unwritable state directory must refuse the Start as a configuration error: {refused:?}"
        );
        ensure!(
            take_created(&directory).is_empty(),
            "a runner was created without its cache"
        );
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// AC4 end to end: the hourly check empties the cache only when it is over the limit and the
/// agent runs no runner container, through a throwaway container from the last cached runner's
/// image (the files a root job wrote are not the agent's to delete), and leaves fresh, empty
/// `npm/` and `cargo/` behind. Before any cached runner has started there is no image to empty
/// with, so it leaves the cache alone.
#[tokio::test]
async fn the_hourly_check_empties_a_full_cache_only_when_no_runner_runs() -> Result<()> {
    let Some(directory) =
        stand_in("the_hourly_check_empties_a_full_cache_only_when_no_runner_runs")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let root = state.join("package-cache");
    // 2 MiB, four folders down: only a walk of the whole tree finds it over a 1 MiB limit.
    let deep = root.join("cargo/registry/src/index-0123/some-crate-1.0.0");
    fs::create_dir_all(&deep)?;
    fs::create_dir_all(root.join("npm/_cacache"))?;
    let big = deep.join("big.rs");
    fs::write(&big, vec![b'x'; 2 * 1024 * 1024])?;
    fs::write(root.join("npm/_cacache/entry"), "an npm entry")?;
    let small_limit = 1024 * 1024;
    let idle = || fs::write(directory.join("ps-output"), "");
    let busy = || fs::write(directory.join("ps-output"), "4f2a9c1d0b7e\n");
    let intact = || big.exists() && root.join("npm/_cacache/entry").exists();

    // Over the limit and idle, but no cached runner has started since the agent did.
    idle()?;
    let fresh = PackageCache::new(state.clone(), small_limit);
    let checked = docker::check_package_cache(&fresh).await;
    ensure!(
        matches!(checked, Ok(false)) && intact() && docker_runs(&directory) == 0,
        "with no runner image known, the check must leave the cache alone: {checked:?}"
    );

    // Under the limit, idle.
    let roomy = PackageCache::new(state.clone(), PLENTY);
    let started = DockerRuntime::new(None, None)
        .with_package_cache(roomy.clone())
        .call(github_start()?)
        .await;
    ensure!(is_succeeded(&started), "{started:?}");
    let checked = docker::check_package_cache(&roomy).await;
    ensure!(
        matches!(checked, Ok(false)) && intact() && docker_runs(&directory) == 0,
        "a cache under its limit must not be emptied: {checked:?}"
    );

    // Over the limit, a runner running.
    let full = PackageCache::new(state.clone(), small_limit);
    let started = DockerRuntime::new(None, None)
        .with_package_cache(full.clone())
        .call(github_start()?)
        .await;
    ensure!(is_succeeded(&started), "{started:?}");
    let created = take_created(&directory);
    let runner_image = created
        .iter()
        .find(|arg| arg.as_str() == IMAGE)
        .with_context(|| format!("no image in {created:?}"))?
        .clone();
    busy()?;
    let checked = docker::check_package_cache(&full).await;
    ensure!(
        matches!(checked, Ok(false)) && intact() && docker_runs(&directory) == 0,
        "the cache must not be emptied while a runner runs: {checked:?}"
    );
    let calls = fs::read_to_string(directory.join("calls"))?;
    ensure!(
        calls.lines().any(|line| {
            (line.starts_with("ps ") || line.starts_with("container "))
                && (line.contains("io.gridops.fleet.environment") || line.contains(MOUNT_POINT))
        }),
        "the check must list the agent's runner containers: {calls}"
    );

    // Over the limit, idle: emptied.
    idle()?;
    let checked = docker::check_package_cache(&full).await;
    ensure!(
        matches!(checked, Ok(true)),
        "a full cache with no runner running must be emptied: {checked:?}"
    );
    ensure!(
        docker_runs(&directory) == 1,
        "the files are emptied by one throwaway container"
    );
    let run: Vec<String> = fs::read(directory.join("run-args"))?
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    let joined = run.join(" ");
    ensure!(
        run.iter().any(|arg| arg == "--rm")
            && run.contains(&runner_image)
            && (joined.contains("--network none") || joined.contains("--network=none"))
            && joined.contains("find /w -mindepth 1 -delete"),
        "the cache must be emptied by a throwaway, networkless container from the runner's image: {run:?}"
    );
    ensure!(!big.exists(), "the cache still holds what it held");
    for folder in [root.clone(), root.join("npm"), root.join("cargo")] {
        ensure!(
            mode(&folder)? == 0o755,
            "{} must be there again with mode 0755 after emptying",
            folder.display()
        );
    }
    ensure!(
        fs::read_dir(root.join("npm"))?.next().is_none()
            && fs::read_dir(root.join("cargo"))?.next().is_none(),
        "npm/ and cargo/ must be empty after emptying"
    );
    let left: Vec<String> = fs::read_dir(&state)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    ensure!(
        left == ["package-cache"],
        "emptying must leave nothing else in the state directory: {left:?}"
    );

    // Now under the limit: nothing more to do.
    let checked = docker::check_package_cache(&full).await;
    ensure!(
        matches!(checked, Ok(false)) && docker_runs(&directory) == 1,
        "an emptied cache is under its limit: {checked:?}"
    );
    Ok(())
}

/// AC5: two `cargo fetch` processes run at once with the `CARGO_HOME` a runner gets (mapped to
/// the host through its mount) and both succeed: Cargo's own locks live in that shared
/// `CARGO_HOME`, so the two extract the same crates one after the other. The crates come from a
/// local registry, so no network is needed.
#[test]
fn two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed() -> Result<()> {
    let scratch_temp = tempfile::Builder::new()
        .prefix("gridops-cargo-share-")
        .tempdir()?;
    let scratch = scratch_temp.path().to_path_buf();
    let result = concurrent_fetches(&scratch);
    // Cargo leaves read-only files; the folder is removed when `scratch_temp` drops.
    make_writable(&scratch);
    result
}

fn concurrent_fetches(scratch: &Path) -> Result<()> {
    const CRATES: usize = 12;
    const FILES: usize = 40;
    let state = scratch.join("state");
    fs::create_dir(&state)?;
    let cache = PackageCache::new(state.clone(), PLENTY);
    cache.prepare()?;
    let args = cache.runner_args();
    let cargo_home = host_path(&args, "CARGO_HOME")?;
    ensure!(
        cargo_home == state.join("package-cache/cargo") && cargo_home.is_dir(),
        "CARGO_HOME must be the prepared cargo/ folder of the cache: {}",
        cargo_home.display()
    );

    // A local registry of CRATES crates of FILES files each.
    let registry = scratch.join("registry");
    let sources = scratch.join("sources");
    let mut dependencies = String::new();
    for number in 0..CRATES {
        let name = format!("gcdep{number:02}");
        let package = sources.join(format!("{name}-0.1.0"));
        fs::create_dir_all(package.join("src"))?;
        fs::write(
            package.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )?;
        let mut lib = String::new();
        for file in 0..FILES {
            fs::write(
                package.join(format!("src/m{file}.rs")),
                format!("pub const V: usize = {file};\n"),
            )?;
            writeln!(lib, "pub mod m{file};")?;
        }
        fs::write(package.join("src/lib.rs"), lib)?;
        fs::create_dir_all(&registry)?;
        let archive = registry.join(format!("{name}-0.1.0.crate"));
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&sources)
            .arg(format!("{name}-0.1.0"))
            .status()?;
        ensure!(status.success(), "tar could not pack {name}");
        let mut checksum = String::new();
        for byte in Sha256::digest(fs::read(&archive)?) {
            write!(checksum, "{byte:02x}")?;
        }
        let index = registry.join("index").join(&name[0..2]).join(&name[2..4]);
        fs::create_dir_all(&index)?;
        fs::write(
            index.join(&name),
            format!(
                "{}\n",
                json!({"name": name, "vers": "0.1.0", "deps": [], "cksum": checksum, "features": {}, "yanked": false})
            ),
        )?;
        writeln!(dependencies, "{name} = \"0.1.0\"")?;
    }

    // Two projects (each job has its own checkout) that need all of them.
    let mut projects = Vec::new();
    for project in ["job-a", "job-b"] {
        let path = scratch.join(project);
        fs::create_dir_all(path.join("src"))?;
        fs::create_dir_all(path.join(".cargo"))?;
        fs::write(
            path.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{project}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{dependencies}"
            ),
        )?;
        fs::write(path.join("src/lib.rs"), "")?;
        fs::write(
            path.join(".cargo/config.toml"),
            format!(
                "[source.crates-io]\nreplace-with = \"local\"\n\n[source.local]\nlocal-registry = \"{}\"\n",
                registry.display()
            ),
        )?;
        projects.push(path);
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let children = projects
        .iter()
        .map(|project| {
            let mut command = Command::new(&cargo);
            command
                .arg("fetch")
                .current_dir(project)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            // Only the runner's CARGO_HOME, nothing of the build running this test.
            for (name, _) in std::env::vars_os() {
                if name.to_string_lossy().starts_with("CARGO_") {
                    command.env_remove(name);
                }
            }
            command.env("CARGO_HOME", &cargo_home).spawn()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    for (child, project) in children.into_iter().zip(&projects) {
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "cargo fetch in {} failed while another ran with the same CARGO_HOME:\n{}",
            project.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    ensure!(
        cargo_home.join(".package-cache").exists(),
        "Cargo's lock must live in the shared CARGO_HOME"
    );
    let sources_root = cargo_home.join("registry/src");
    let registries: Vec<PathBuf> = fs::read_dir(&sources_root)
        .with_context(|| format!("nothing was extracted into {}", sources_root.display()))?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    ensure!(
        registries.len() == 1,
        "both fetches must share one extraction folder: {registries:?}"
    );
    for number in 0..CRATES {
        let extracted = registries[0].join(format!("gcdep{number:02}-0.1.0"));
        ensure!(
            extracted.join(".cargo-ok").exists()
                && extracted.join(format!("src/m{}.rs", FILES - 1)).exists(),
            "{} was not extracted completely",
            extracted.display()
        );
    }
    Ok(())
}

// The integrity pass (#300).

/// The folder Cargo names after crates.io's sparse index, under `registry/index`, `registry/cache`
/// and `registry/src` alike.
const INDEX: &str = "index.crates.io-1949cf8c6b5b557f";

/// A fresh folder under the system's temp folder, removed when it is dropped.
fn scratch(prefix: &str) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(&format!("{prefix}-"))
        .tempdir()?)
}

fn sha256_hex(bytes: &[u8]) -> Result<String> {
    let mut hex = String::new();
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

/// The bytes the registry served for `name`-`version` (what its index checksums).
fn crate_bytes(name: &str, version: &str) -> Vec<u8> {
    format!("the .crate of {name} {version}, as the registry served it").into_bytes()
}

/// `registry/cache/<index>/<name>-<version>.crate`, relative to the Cargo home.
fn crate_file(name: &str, version: &str) -> PathBuf {
    Path::new("registry/cache")
        .join(INDEX)
        .join(format!("{name}-{version}.crate"))
}

/// `registry/src/<index>/<name>-<version>`, relative to the Cargo home.
fn src_dir(name: &str, version: &str) -> PathBuf {
    Path::new("registry/src")
        .join(INDEX)
        .join(format!("{name}-{version}"))
}

/// Where Cargo keeps `name`'s sparse-index cache file: `1/`, `2/`, `3/<first letter>/` or
/// `<first two>/<next two>/`, then the name in lowercase.
fn index_cache_file(home: &Path, name: &str) -> PathBuf {
    let lower = name.to_ascii_lowercase();
    let prefix = match lower.len() {
        1 => "1".to_owned(),
        2 => "2".to_owned(),
        3 => format!("3/{}", &lower[..1]),
        _ => format!("{}/{}", &lower[..2], &lower[2..4]),
    };
    home.join("registry/index")
        .join(INDEX)
        .join(".cache")
        .join(prefix)
        .join(lower)
}

/// Writes `name`'s sparse-index cache file in Cargo's on-disk format: the cache version byte (3),
/// the index version as a `u32` LE (2), the etag line and a NUL, then for each version the
/// version, a NUL, its index JSON line and a NUL (as `~/.cargo/registry/index/*/.cache` holds).
fn write_index(home: &Path, name: &str, versions: &[(&str, &str)]) -> Result<()> {
    let mut bytes = vec![3_u8];
    bytes.extend(2_u32.to_le_bytes());
    bytes.extend_from_slice(b"etag: \"f6430b16562da0306dc1a37b4e740359\"");
    bytes.push(0);
    for (version, cksum) in versions {
        bytes.extend_from_slice(version.as_bytes());
        bytes.push(0);
        let line = json!({
            "name": name,
            "vers": version,
            "deps": [],
            "cksum": cksum,
            "features": {},
            "yanked": false,
        });
        bytes.extend_from_slice(line.to_string().as_bytes());
        bytes.push(0);
    }
    let file = index_cache_file(home, name);
    fs::create_dir_all(file.parent().context("an index cache file has a folder")?)?;
    fs::write(file, bytes)?;
    Ok(())
}

/// Writes the `.crate` of `name`-`version` holding `content`, answering its size.
fn write_crate(home: &Path, name: &str, version: &str, content: &[u8]) -> Result<u64> {
    let file = home.join(crate_file(name, version));
    fs::create_dir_all(file.parent().context("a .crate has a folder")?)?;
    fs::write(file, content)?;
    Ok(content.len() as u64)
}

/// Extracts `name`-`version` as Cargo leaves it (its `.cargo-ok` marker and two files),
/// answering the bytes of its files.
fn write_src(home: &Path, name: &str, version: &str) -> Result<u64> {
    let folder = home.join(src_dir(name, version));
    fs::create_dir_all(folder.join("src"))?;
    let files = [
        (".cargo-ok", r#"{"v":1}"#.to_owned()),
        (
            "Cargo.toml",
            format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n"),
        ),
        ("src/lib.rs", "pub fn used() {}\n".repeat(3)),
    ];
    let mut bytes = 0;
    for (file, content) in files {
        fs::write(folder.join(file), &content)?;
        bytes += content.len() as u64;
    }
    Ok(bytes)
}

/// A crate the registry served, as Cargo leaves it: its `.crate`, its source and its index
/// entry (after an older version whose checksum is not its own).
fn write_good_crate(home: &Path, name: &str, version: &str) -> Result<()> {
    let content = crate_bytes(name, version);
    write_crate(home, name, version, &content)?;
    write_src(home, name, version)?;
    write_index(
        home,
        name,
        &[
            ("0.0.1", &"0".repeat(64)),
            (version, &sha256_hex(&content)?),
        ],
    )
}

/// The eviction decision over `home`, on its own thread: answers an error instead of hanging
/// when the walk blocks (on a FIFO it opened, say).
fn evictions_within(home: &Path, limit: Duration) -> Result<Vec<Eviction>> {
    let (sender, receiver) = mpsc::channel();
    let home = home.to_path_buf();
    std::thread::spawn(move || {
        let _ = sender.send(cargo::evictions(&home));
    });
    receiver.recv_timeout(limit).map_err(|_| {
        anyhow::anyhow!(
            "the Cargo walk did not finish within {limit:?}: it blocked on what it read"
        )
    })
}

/// `evictions` as `(path, reason, bytes)`, by path.
fn sorted(evictions: &[Eviction]) -> Vec<(PathBuf, Reason, u64)> {
    let mut list: Vec<_> = evictions
        .iter()
        .map(|eviction| (eviction.path.clone(), eviction.reason, eviction.bytes))
        .collect();
    list.sort_by(|left, right| left.0.cmp(&right.0));
    list
}

/// AC1, on the pure eviction decision over a Cargo home laid out as Cargo leaves it, with
/// sparse-index cache files in Cargo's on-disk format. A `.crate` whose SHA-256 is not the
/// `cksum` its index records for that version is evicted together with its extracted source
/// (`hash-mismatch`), and so is one whose checksum cannot be found (`no-checksum`: no index file,
/// or no line for its version, even when another version's line holds its very checksum). Good
/// crates and their sources are kept whatever their names look like: a `-` in the name (`sha-1`)
/// or in the version (`0.1.0-alpha.1`), capitals, and two- and three-letter names, whose index
/// files sit under `2/` and `3/<letter>/`. Each eviction is a path relative to the Cargo home,
/// with the bytes it frees; the decision itself deletes nothing.
#[test]
fn a_crate_that_does_not_match_its_index_checksum_is_evicted_with_its_source() -> Result<()> {
    let home_temp = scratch("gridops-crate-check")?;
    let home = home_temp.path();
    let result = crate_check(home);
    make_writable(home);
    result
}

fn crate_check(home: &Path) -> Result<()> {
    let good = [
        ("serde", "1.0.200"),
        ("sha-1", "0.10.1"),
        ("pre-release", "0.1.0-alpha.1"),
        ("MixedCase", "1.0.0"),
        ("cc", "1.2.0"),
        ("syn", "2.0.0"),
    ];
    for (name, version) in good {
        write_good_crate(home, name, version)?;
    }
    // On disk: not the bytes its index checksums.
    let bad_crate = write_crate(home, "bad-crate", "1.0.0", b"tampered with")?;
    let bad_src = write_src(home, "bad-crate", "1.0.0")?;
    write_index(
        home,
        "bad-crate",
        &[("1.0.0", &sha256_hex(&crate_bytes("bad-crate", "1.0.0"))?)],
    )?;
    // Its index has no line for 1.0.0, only one for 0.9.0 that holds 1.0.0's checksum.
    let content = crate_bytes("nochk", "1.0.0");
    let nochk_crate = write_crate(home, "nochk", "1.0.0", &content)?;
    let nochk_src = write_src(home, "nochk", "1.0.0")?;
    write_index(home, "nochk", &[("0.9.0", &sha256_hex(&content)?)])?;
    // No index file at all, and never extracted.
    let unindexed_crate = write_crate(
        home,
        "unindexed",
        "3.1.4",
        &crate_bytes("unindexed", "3.1.4"),
    )?;

    let evictions = evictions_within(home, Duration::from_secs(20))?;
    let expected = sorted(&[
        Eviction {
            path: crate_file("bad-crate", "1.0.0"),
            reason: Reason::HashMismatch,
            bytes: bad_crate,
        },
        Eviction {
            path: src_dir("bad-crate", "1.0.0"),
            reason: Reason::HashMismatch,
            bytes: bad_src,
        },
        Eviction {
            path: crate_file("nochk", "1.0.0"),
            reason: Reason::NoChecksum,
            bytes: nochk_crate,
        },
        Eviction {
            path: src_dir("nochk", "1.0.0"),
            reason: Reason::NoChecksum,
            bytes: nochk_src,
        },
        Eviction {
            path: crate_file("unindexed", "3.1.4"),
            reason: Reason::NoChecksum,
            bytes: unindexed_crate,
        },
    ]);
    let got = sorted(&evictions);
    ensure!(
        got == expected,
        "the eviction list is wrong\nexpected: {expected:#?}\ngot:      {got:#?}"
    );
    for (name, version) in good
        .iter()
        .copied()
        .chain([("bad-crate", "1.0.0"), ("nochk", "1.0.0")])
    {
        ensure!(
            home.join(crate_file(name, version)).is_file()
                && home
                    .join(src_dir(name, version))
                    .join(".cargo-ok")
                    .is_file(),
            "the eviction decision must delete nothing, but {name}-{version} is gone"
        );
    }
    Ok(())
}

/// AC2 and the brief's untrusted tree, on the same pure decision. An extracted source whose
/// `.crate` is gone is evicted (`orphan-src`), and a good crate beside it is kept. Links are never
/// followed and nothing at an entry level is read through:
/// - a `.crate` that is a link to a FIFO, or a FIFO itself, never blocks the walk (opening either
///   for reading would wait for a writer that never comes);
/// - a link at the index level (`registry/cache/<link>`, `registry/src/<link>`) leads no eviction
///   into the folder it points to;
/// - a source folder that is a link is at most evicted as the link itself, without counting the
///   bytes it points at.
///
/// Every eviction is a path of plain components under the Cargo home, none of them a link.
#[test]
fn an_orphaned_source_is_evicted_and_links_are_never_followed() -> Result<()> {
    let scratch_temp = scratch("gridops-crate-links")?;
    let scratch = scratch_temp.path();
    let result = untrusted_tree(scratch);
    make_writable(scratch);
    result
}

fn untrusted_tree(scratch: &Path) -> Result<()> {
    const BIG: u64 = 1024 * 1024;
    let home = scratch.join("cargo");
    let outside = scratch.join("outside");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(outside.join("big"))?;
    fs::create_dir_all(outside.join("index/elsewhere-1.0.0"))?;
    let mkfifo = |path: &Path| -> Result<()> {
        let status = Command::new("mkfifo").arg(path).status()?;
        ensure!(status.success(), "mkfifo {} failed", path.display());
        Ok(())
    };
    mkfifo(&outside.join("fifo"))?;
    fs::write(outside.join("big/blob"), vec![b'x'; BIG as usize])?;
    fs::write(outside.join("big/.cargo-ok"), r#"{"v":1}"#)?;
    fs::write(
        outside.join("index/elsewhere-1.0.0.crate"),
        crate_bytes("elsewhere", "1.0.0"),
    )?;
    fs::write(
        outside.join("index/elsewhere-1.0.0/.cargo-ok"),
        r#"{"v":1}"#,
    )?;

    write_good_crate(&home, "serde", "1.0.200")?;
    let orphan = write_src(&home, "orphan", "2.0.0")?;
    let cache = home.join("registry/cache").join(INDEX);
    let src = home.join("registry/src").join(INDEX);
    std::os::unix::fs::symlink(outside.join("fifo"), cache.join("linked-1.0.0.crate"))?;
    write_index(
        &home,
        "linked",
        &[("1.0.0", &sha256_hex(&crate_bytes("linked", "1.0.0"))?)],
    )?;
    mkfifo(&cache.join("fifo-1.0.0.crate"))?;
    write_index(
        &home,
        "fifo",
        &[("1.0.0", &sha256_hex(&crate_bytes("fifo", "1.0.0"))?)],
    )?;
    std::os::unix::fs::symlink(outside.join("big"), src.join("linkdir-1.0.0"))?;
    std::os::unix::fs::symlink(outside.join("index"), home.join("registry/cache/evil"))?;
    std::os::unix::fs::symlink(outside.join("index"), home.join("registry/src/evil"))?;

    let evictions = evictions_within(&home, Duration::from_secs(20))?;
    let got = sorted(&evictions);
    ensure!(
        got.contains(&(src_dir("orphan", "2.0.0"), Reason::OrphanSrc, orphan)),
        "the source of a crate whose .crate is gone must be evicted as orphan-src with its bytes: {got:#?}"
    );
    ensure!(
        !got.iter()
            .any(|(path, _, _)| path == &crate_file("serde", "1.0.200")
                || path == &src_dir("serde", "1.0.200")),
        "a good crate must be kept: {got:#?}"
    );
    for (path, _, bytes) in &got {
        ensure!(
            path.components()
                .all(|component| matches!(component, std::path::Component::Normal(_))),
            "an eviction must be a relative path of plain components: {}",
            path.display()
        );
        for ancestor in path.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                continue;
            }
            let kind = fs::symlink_metadata(home.join(ancestor))?.file_type();
            ensure!(
                kind.is_dir() && !kind.is_symlink(),
                "the eviction {} goes through {}, which is not a real folder: a link was followed",
                path.display(),
                ancestor.display()
            );
        }
        if path == &src_dir("linkdir", "1.0.0") {
            ensure!(
                *bytes < BIG,
                "a source folder that is a link was followed to count {bytes} bytes"
            );
        }
    }
    Ok(())
}

/// AC3's decision over a fake `docker ps -q` listing, which `should_empty` shares: no runner runs
/// only when the listing names no container. Blank lines name none.
#[test]
fn no_runner_runs_only_when_the_listing_names_no_container() {
    assert!(package_cache::no_runner_running(""));
    assert!(package_cache::no_runner_running("\n  \n"));
    assert!(!package_cache::no_runner_running("4f2a9c1d0b7e\n"));
    assert!(!package_cache::no_runner_running(
        "\n4f2a9c1d0b7e\n9e8d7c6b5a41"
    ));
}

/// The value of `flag` in `args`, given as `flag value` or `flag=value`: the first one.
fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let joined = format!("{flag}=");
    args.iter().enumerate().find_map(|(index, arg)| {
        if arg == flag {
            args.get(index + 1).map(String::as_str)
        } else {
            arg.strip_prefix(&joined)
        }
    })
}

/// Whether `args` hold `flag value` or `flag=value`.
fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    let joined = format!("{flag}={value}");
    args.windows(2)
        .any(|pair| pair[0] == flag && pair[1] == value)
        || args.contains(&joined)
}

/// The values of every `--mount` in `args`.
fn mounts(args: &[String]) -> Vec<String> {
    let mut found: Vec<String> = args
        .windows(2)
        .filter(|pair| pair[0] == "--mount")
        .map(|pair| pair[1].clone())
        .collect();
    found.extend(
        args.iter()
            .filter_map(|arg| arg.strip_prefix("--mount=").map(str::to_owned)),
    );
    found
}

/// Where the one `value` in `args` is, failing unless there is exactly one.
fn single_position(args: &[String], value: &str) -> Result<usize> {
    let positions: Vec<usize> = args
        .iter()
        .enumerate()
        .filter(|(_, arg)| *arg == value)
        .map(|(index, _)| index)
        .collect();
    match positions.as_slice() {
        [one] => Ok(*one),
        _ => anyhow::bail!("{value} must appear exactly once: {args:?}"),
    }
}

/// A file of NUL-separated arguments the stand-in wrote.
fn nul_args(file: &Path) -> Result<Vec<String>> {
    Ok(fs::read(file)
        .with_context(|| format!("{} was not written", file.display()))?
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect())
}

fn is_npm(program: &str) -> bool {
    program == "npm" || program.ends_with("/npm")
}

/// Checks the npm verify container's arguments (`args`, from the image's own arguments up to the
/// command): `npm cache verify --cache <dir> --logs-max 200` after the image, where `<dir>` is `root/npm` through
/// a read-write bind `--mount` before the image (never `-v`), and no runner label. With `whole`,
/// `args` are a whole recorded `docker run`, so the program itself must be npm: npm as the
/// entrypoint, or an emptied entrypoint and `npm` first after the image. The pure argument
/// function may leave the entrypoint to the shared `docker run` helper.
fn check_npm_verify_args(args: &[String], root: &Path, whole: bool) -> Result<()> {
    let image_at = single_position(args, IMAGE)?;
    let (before, rest) = args.split_at(image_at);
    let after = &rest[1..];
    ensure!(
        !args.iter().any(|arg| arg.contains(RUNNER_LABEL)),
        "the npm verify container must not carry the runner label: {args:?}"
    );
    let entrypoint = flag_value(before, "--entrypoint");
    let command = match after.first() {
        Some(first) if is_npm(first) => {
            ensure!(
                !whole || entrypoint == Some(""),
                "npm after the image runs only with an emptied --entrypoint: {args:?}"
            );
            &after[1..]
        }
        _ => {
            ensure!(
                entrypoint.is_some_and(is_npm) || (!whole && entrypoint.is_none()),
                "the npm verify container must run npm: {args:?}"
            );
            after
        }
    };
    ensure!(
        command.starts_with(&["cache".to_owned(), "verify".to_owned()]),
        "the npm verify container must run `npm cache verify`: {args:?}"
    );
    let cache = flag_value(command, "--cache")
        .with_context(|| format!("`npm cache verify` must be given --cache: {args:?}"))?;
    ensure!(
        flag_value(command, "--logs-max") == Some("200"),
        "`npm cache verify` must keep the runners' 200 debug logs (#384), or it rotates them down to npm's default of 10: {args:?}"
    );
    ensure!(
        !before
            .iter()
            .any(|arg| arg == "-v" || arg == "--volume" || arg.starts_with("--volume=")),
        "the npm verify container must mount the cache with --mount, not -v: {args:?}"
    );
    let host = mounts(before).iter().find_map(|value| {
        let fields = mount_fields(value);
        if mount_field(&fields, &["type"]) != Some("bind")
            || fields
                .iter()
                .any(|(key, _)| *key == "readonly" || *key == "ro")
        {
            return None;
        }
        let source = mount_field(&fields, &["source", "src"])?;
        let target = mount_field(&fields, &["target", "destination", "dst"])?;
        let rest = cache.strip_prefix(target)?;
        if !(rest.is_empty() || rest.starts_with('/')) {
            return None;
        }
        Some(Path::new(source).join(rest.trim_start_matches('/')))
    });
    ensure!(
        host.as_deref() == Some(root.join("npm").as_path()),
        "`--cache {cache}` must be the cache's npm/ folder ({}) through a read-write bind --mount: {args:?}",
        root.join("npm").display()
    );
    Ok(())
}

/// AC4's pure argument function: the npm verify container gets the cache's `npm/` folder
/// read-write through a bind `--mount`, and runs `npm cache verify --cache <that folder>` from
/// the image it is given, with no runner label.
#[test]
fn npm_cache_verify_gets_the_cache_npm_folder_through_a_bind_mount() -> Result<()> {
    let cache = PackageCache::new(PathBuf::from("/var/lib/gridops-agent"), PLENTY);
    let args = cache.npm_verify_args(IMAGE);
    check_npm_verify_args(&args, &cache.root(), false)
}

/// Lines of `log` grouped into records: a line that does not start with a timestamp's digit
/// continues the record before it.
fn log_records(log: &str) -> Vec<String> {
    let mut records: Vec<String> = Vec::new();
    for line in log.lines() {
        match records.last_mut() {
            Some(record) if !line.starts_with(|c: char| c.is_ascii_digit()) => {
                record.push('\n');
                record.push_str(line);
            }
            _ => records.push(line.to_owned()),
        }
    }
    records
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}

/// Everything the agent logs from here on, at debug and above (in a rerun, which is a process of
/// its own).
fn capture_logs() -> Result<Captured> {
    let captured = Captured::default();
    let writer = captured.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .try_init()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(captured)
}

/// A GitHub Start through a runtime with `cache`, which the test needs to succeed: it gives the
/// cache the runner image its throwaway containers run from.
async fn start_with(cache: &PackageCache) -> Result<()> {
    let started = DockerRuntime::new(None, None)
        .with_package_cache(cache.clone())
        .call(github_start()?)
        .await;
    ensure!(is_succeeded(&started), "the Start failed: {started:?}");
    Ok(())
}

fn calls(directory: &Path) -> String {
    fs::read_to_string(directory.join("calls")).unwrap_or_default()
}

/// The lines of a file the stand-in appends to.
fn lines(file: &Path) -> Vec<String> {
    fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn lists_the_runners(calls: &str) -> bool {
    calls.lines().any(|line| {
        (line.starts_with("ps ") || line.starts_with("container "))
            && (line.contains(RUNNER_LABEL) || line.contains(MOUNT_POINT))
    })
}

/// Whether the `docker` call `line` is an `rm -f` (or `--force`) naming `name`.
fn removes_by_force(line: &str, name: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    let words = words
        .strip_prefix(&["container"])
        .unwrap_or(words.as_slice());
    words.first() == Some(&"rm")
        && words.iter().any(|word| {
            *word == "--force"
                || (word.starts_with('-') && !word.starts_with("--") && word.contains('f'))
        })
        && words.contains(&name)
}

async fn wait_for(path: &Path, limit: Duration) -> bool {
    let began = Instant::now();
    while began.elapsed() < limit {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    path.exists()
}

/// AC3: the pass does nothing while a runner container of the agent is running, by the same
/// listing as the size check (`ps` naming the agent's label): no container runs, nothing is
/// deleted, a crate that fails its check included. And before any runner got the cache since
/// the agent started, there is no image to run its containers from, so it does nothing either.
#[tokio::test]
async fn the_pass_does_nothing_while_a_runner_runs() -> Result<()> {
    let Some(directory) = stand_in("the_pass_does_nothing_while_a_runner_runs")? else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let cache = PackageCache::new(state.clone(), PLENTY);
    cache.prepare()?;
    let home = cache.root().join("cargo");
    write_crate(&home, "bad-crate", "1.0.0", b"tampered with")?;
    write_src(&home, "bad-crate", "1.0.0")?;
    write_index(
        &home,
        "bad-crate",
        &[("1.0.0", &sha256_hex(&crate_bytes("bad-crate", "1.0.0"))?)],
    )?;
    let intact = || {
        home.join(crate_file("bad-crate", "1.0.0")).exists()
            && home.join(src_dir("bad-crate", "1.0.0")).exists()
    };
    fs::write(directory.join("ps-output"), "")?;

    let verified = docker::verify_package_cache(&cache).await;
    ensure!(
        verified.is_ok() && intact() && docker_runs(&directory) == 0,
        "with no runner image known, the pass must do nothing: {verified:?}\n{}",
        calls(&directory)
    );

    start_with(&cache).await?;
    fs::write(directory.join("ps-output"), "4f2a9c1d0b7e\n")?;
    let verified = docker::verify_package_cache(&cache).await;
    ensure!(
        verified.is_ok(),
        "a runner running is no failure: {verified:?}"
    );
    let calls = calls(&directory);
    ensure!(
        docker_runs(&directory) == 0 && intact(),
        "while a runner runs the pass must run no container and delete nothing:\n{calls}"
    );
    ensure!(
        lists_the_runners(&calls),
        "the pass must list the agent's runner containers:\n{calls}"
    );
    Ok(())
}

/// AC6, with AC1 and AC2 end to end. With no runner running, the pass deletes its whole eviction
/// list in **one** throwaway container from the runner's image:
/// - the cache's `cargo/` bind-mounted with `--mount` (read-write, never `-v`);
/// - `remove_shared_folder`'s hardening: `--rm --pull=never --network none --cap-drop ALL
///   --cap-add DAC_OVERRIDE --cap-add FOWNER`, and no runner label;
/// - `rm` as the entrypoint (never a shell and `-c`), recursive and forced;
/// - the paths as separate arguments after `--`, each inside the mount (relative to a `--workdir`
///   in it, or absolute under it), each evicted source's `.cargo-ok` before its folder, so a
///   deletion cut short leaves Cargo a folder it extracts again.
///
/// The evicted crate, its source and the orphaned source are gone; the good crate is kept. So is
/// a crate Cargo replaced with good bytes between the first hash and the deletion (here while the
/// pass lists the runners under its lock): the candidates are hashed again before deleting.
#[tokio::test]
async fn the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash() -> Result<()>
{
    let Some(directory) =
        stand_in("the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let cache = PackageCache::new(state.clone(), PLENTY);
    start_with(&cache).await?;
    let home = cache.root().join("cargo");
    write_good_crate(&home, "serde", "1.0.200")?;
    write_crate(&home, "bad-crate", "1.0.0", b"tampered with")?;
    write_src(&home, "bad-crate", "1.0.0")?;
    write_index(
        &home,
        "bad-crate",
        &[("1.0.0", &sha256_hex(&crate_bytes("bad-crate", "1.0.0"))?)],
    )?;
    write_src(&home, "orphan", "2.0.0")?;
    // Bad when first hashed, good by the time the pass holds its lock and lists the runners.
    write_crate(&home, "fixed-later", "1.0.0", b"half downloaded")?;
    write_src(&home, "fixed-later", "1.0.0")?;
    let fixed = crate_bytes("fixed-later", "1.0.0");
    write_index(&home, "fixed-later", &[("1.0.0", &sha256_hex(&fixed)?)])?;
    let good_copy = directory.join("fixed-later.crate");
    fs::write(&good_copy, &fixed)?;
    let hook = directory.join("ps-hook");
    fs::write(
        &hook,
        format!(
            "#!/usr/bin/env bash\ncp '{}' '{}'\n",
            good_copy.display(),
            home.join(crate_file("fixed-later", "1.0.0")).display()
        ),
    )?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    fs::write(directory.join("ps-output"), "")?;

    let verified = docker::verify_package_cache(&cache).await;
    ensure!(verified.is_ok(), "the pass failed: {verified:?}");
    let deletions = lines(&directory.join("delete-runs")).len();
    ensure!(
        deletions == 1,
        "the evictions must be deleted by exactly one throwaway container, not {deletions}:\n{}",
        calls(&directory)
    );
    let args = nul_args(&directory.join("delete-run-args"))?;
    let image_at = single_position(&args, IMAGE)?;
    let (before, rest) = args.split_at(image_at);
    let after = &rest[1..];
    for (flag, value) in [
        ("--pull", "never"),
        ("--network", "none"),
        ("--cap-drop", "ALL"),
        ("--cap-add", "DAC_OVERRIDE"),
        ("--cap-add", "FOWNER"),
    ] {
        ensure!(
            has_pair(before, flag, value),
            "the deletion container needs {flag} {value} before its image: {args:?}"
        );
    }
    ensure!(
        before.iter().any(|arg| arg == "--rm"),
        "the deletion container needs --rm: {args:?}"
    );
    ensure!(
        !args.iter().any(|arg| arg.contains(RUNNER_LABEL)),
        "the deletion container must not carry the runner label: {args:?}"
    );
    ensure!(
        flag_value(before, "--entrypoint")
            .is_some_and(|program| program == "rm" || program.ends_with("/rm"))
            && !args.iter().any(|arg| arg == "-c"),
        "the deletion container must run rm as its entrypoint, never a shell: {args:?}"
    );
    ensure!(
        !before
            .iter()
            .any(|arg| arg == "-v" || arg == "--volume" || arg.starts_with("--volume=")),
        "the deletion container must mount with --mount, not -v: {args:?}"
    );
    let mounted = mounts(before);
    ensure!(
        mounted.len() == 1,
        "the deletion container must have exactly one mount: {args:?}"
    );
    let fields = mount_fields(&mounted[0]);
    let target = mount_field(&fields, &["target", "destination", "dst"])
        .with_context(|| format!("the mount has no target: {}", mounted[0]))?
        .to_owned();
    ensure!(
        mount_field(&fields, &["type"]) == Some("bind")
            && mount_field(&fields, &["source", "src"]) == home.to_str()
            && !fields
                .iter()
                .any(|(key, _)| *key == "readonly" || *key == "ro"),
        "the deletion container must bind-mount the cache's cargo/ ({}) read-write: {}",
        home.display(),
        mounted[0]
    );
    let dashes = after
        .iter()
        .position(|arg| arg == "--")
        .with_context(|| format!("the paths must come after --: {args:?}"))?;
    let options = &after[..dashes];
    let short = |letter: char| {
        options
            .iter()
            .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains(letter))
    };
    ensure!(
        (short('r') || short('R') || options.iter().any(|arg| arg == "--recursive"))
            && (short('f') || options.iter().any(|arg| arg == "--force")),
        "rm must be recursive and forced: {args:?}"
    );
    let workdir = flag_value(before, "--workdir").or_else(|| flag_value(before, "-w"));
    let mut deleted = Vec::new();
    for path in &after[dashes + 1..] {
        let inside = if let Some(absolute) = path.strip_prefix(&format!("{target}/")) {
            PathBuf::from(absolute)
        } else {
            let base = match workdir {
                Some(folder) if folder == target => String::new(),
                Some(folder) => folder
                    .strip_prefix(&format!("{target}/"))
                    .map(str::to_owned)
                    .with_context(|| {
                        format!("the working directory {folder} is outside the mount {target}")
                    })?,
                None => anyhow::bail!(
                    "{path} is relative, so the working directory must be the mount {target}: {args:?}"
                ),
            };
            ensure!(
                !path.starts_with('/'),
                "{path} is outside the mount {target}"
            );
            Path::new(&base).join(path)
        };
        deleted.push(inside);
    }
    let marker = |name: &str, version: &str| src_dir(name, version).join(".cargo-ok");
    let mut expected = vec![
        crate_file("bad-crate", "1.0.0"),
        src_dir("bad-crate", "1.0.0"),
        marker("bad-crate", "1.0.0"),
        src_dir("orphan", "2.0.0"),
        marker("orphan", "2.0.0"),
    ];
    expected.sort();
    let mut got = deleted.clone();
    got.sort();
    ensure!(
        got == expected,
        "the deletion container must get exactly the evictions (and their .cargo-ok markers)\nexpected: {expected:#?}\ngot:      {deleted:#?}"
    );
    for (name, version) in [("bad-crate", "1.0.0"), ("orphan", "2.0.0")] {
        let folder = deleted
            .iter()
            .position(|path| *path == src_dir(name, version));
        let ok = deleted
            .iter()
            .position(|path| *path == marker(name, version));
        ensure!(
            ok < folder,
            "{name}-{version}/.cargo-ok must come before its folder: {deleted:#?}"
        );
    }
    ensure!(
        !home.join(crate_file("bad-crate", "1.0.0")).exists()
            && !home.join(src_dir("bad-crate", "1.0.0")).exists()
            && !home.join(src_dir("orphan", "2.0.0")).exists(),
        "the evicted crate, its source and the orphaned source must be gone"
    );
    for (name, version) in [("serde", "1.0.200"), ("fixed-later", "1.0.0")] {
        ensure!(
            home.join(crate_file(name, version)).is_file()
                && home
                    .join(src_dir(name, version))
                    .join(".cargo-ok")
                    .is_file(),
            "{name}-{version} is good when deleted, so it must be kept"
        );
    }
    Ok(())
}

/// AC4 through the stand-in, and the brief's interruption in the direction no AC names: a Start
/// that finished before the pass does not cut it short. With no runner running, the pass runs
/// `npm cache verify` in its own container named `gridops-npm-verify-…` (`--rm`, no runner label)
/// from the runner's image, with the cache's `npm/` folder bind-mounted, and lets it run to its
/// end. A verify that fails is logged at warn with the tail of npm's stderr, and the pass still
/// answers `Ok`: nothing here fails the agent.
#[tokio::test]
async fn npm_cache_verify_runs_in_a_named_container_and_its_failure_is_only_logged() -> Result<()> {
    let Some(directory) =
        stand_in("npm_cache_verify_runs_in_a_named_container_and_its_failure_is_only_logged")?
    else {
        return Ok(());
    };
    let logs = capture_logs()?;
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let cache = PackageCache::new(state.clone(), PLENTY);
    start_with(&cache).await?;
    fs::write(directory.join("ps-output"), "")?;

    let verified = docker::verify_package_cache(&cache).await;
    ensure!(verified.is_ok(), "the pass failed: {verified:?}");
    let runs = lines(&directory.join("npm-runs"));
    ensure!(
        runs.len() == 1,
        "the pass must run npm cache verify once, in a container named gridops-npm-verify-…: {runs:?}\n{}",
        calls(&directory)
    );
    let args = nul_args(&directory.join("npm-run-args"))?;
    check_npm_verify_args(&args, &cache.root(), true)?;
    ensure!(
        args.iter().any(|arg| arg == "--rm"),
        "the npm verify container must be removed when it ends (--rm): {args:?}"
    );
    let ended = fs::read_to_string(directory.join("npm-ended")).unwrap_or_default();
    ensure!(
        ended.trim() == "self",
        "a Start that finished before the pass must not cut the verify short: it ended {ended:?}\n{}",
        calls(&directory)
    );

    fs::write(directory.join("npm-mode"), "fail")?;
    let verified = docker::verify_package_cache(&cache).await;
    ensure!(
        verified.is_ok(),
        "a failed npm cache verify must not fail the pass: {verified:?}"
    );
    ensure!(
        lines(&directory.join("npm-runs")).len() == 2,
        "the second pass must run npm cache verify again"
    );
    let log = logs.text();
    ensure!(
        log_records(&log)
            .iter()
            .any(|record| record.contains(" WARN ")
                && record.contains("Package cache")
                && record.contains("verify broke")),
        "a failed npm cache verify must be logged at warn, with the tail of its stderr:\n{log}"
    );
    Ok(())
}

/// AC5: a GitHub Start issued while the pass runs `npm cache verify` gets the package-cache lock
/// within 5 s: the pass removes the verify container with `docker rm -f` and lets go of the lock.
/// The stand-in's verify would otherwise run for 20 s.
#[tokio::test]
async fn a_start_during_npm_verify_gets_the_lock_within_5_s_and_the_container_is_removed()
-> Result<()> {
    let Some(directory) = stand_in(
        "a_start_during_npm_verify_gets_the_lock_within_5_s_and_the_container_is_removed",
    )?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let cache = PackageCache::new(state.clone(), PLENTY);
    start_with(&cache).await?;
    fs::write(directory.join("ps-output"), "")?;
    fs::write(directory.join("npm-mode"), "wait")?;

    let runtime = DockerRuntime::new(None, None).with_package_cache(cache.clone());
    let request = github_start()?;
    let running = directory.join("npm-running");
    let pass = docker::verify_package_cache(&cache);
    let start = async {
        if !wait_for(&running, Duration::from_secs(15)).await {
            return None;
        }
        let began = Instant::now();
        let response = runtime.call(request).await;
        Some((response, began.elapsed()))
    };
    let (verified, started) =
        tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(pass, start) })
            .await
            .with_context(|| {
                format!(
                    "the pass and the Start did not end within 60 s:\n{}",
                    calls(&directory)
                )
            })?;
    let (response, took) = started.with_context(|| {
        format!(
            "the pass never ran npm cache verify:\n{}",
            calls(&directory)
        )
    })?;
    ensure!(is_succeeded(&response), "the Start failed: {response:?}");
    ensure!(
        took < Duration::from_secs(5),
        "a Start during npm cache verify took {took:?} to get the package-cache lock:\n{}",
        calls(&directory)
    );
    ensure!(
        verified.is_ok(),
        "a verify cut short by a Start is no failure: {verified:?}"
    );
    let name = lines(&directory.join("npm-runs"))
        .last()
        .cloned()
        .context("no npm verify container ran")?;
    let calls = calls(&directory);
    let ran_at = calls
        .lines()
        .position(|line| {
            (line.starts_with("run ") || line.starts_with("container run ")) && line.contains(&name)
        })
        .with_context(|| format!("no run of {name}:\n{calls}"))?;
    ensure!(
        calls
            .lines()
            .skip(ran_at + 1)
            .any(|line| removes_by_force(line, &name)),
        "the verify container must be removed with `docker rm -f {name}`:\n{calls}"
    );
    let ended = fs::read_to_string(directory.join("npm-ended")).unwrap_or_default();
    ensure!(
        ended.trim() != "self",
        "the verify container ran to its end instead of being removed"
    );
    Ok(())
}

/// The interruption in the window architecture review warned about: a Start that begins waiting
/// while the pass already holds the lock but has not yet started `npm cache verify` (here: while
/// it lists the runners just before the verify) still gets the lock within 5 s, rather than after
/// the whole verify. A first pass, with no Start during it, counts the pass's listings, so the
/// Start lands in the last one; that first pass also shows a Start before it does not cut it
/// short.
#[tokio::test]
async fn a_start_that_waits_before_npm_verify_begins_still_gets_the_lock_within_5_s() -> Result<()>
{
    let Some(directory) =
        stand_in("a_start_that_waits_before_npm_verify_begins_still_gets_the_lock_within_5_s")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let cache = PackageCache::new(state.clone(), PLENTY);
    start_with(&cache).await?;
    fs::write(directory.join("ps-output"), "")?;

    let verified = docker::verify_package_cache(&cache).await;
    ensure!(verified.is_ok(), "the first pass failed: {verified:?}");
    let listings: u32 = fs::read_to_string(directory.join("ps-count"))
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or(0);
    let ended = fs::read_to_string(directory.join("npm-ended")).unwrap_or_default();
    ensure!(
        listings >= 1 && ended.trim() == "self",
        "the first pass must list the runners and run npm cache verify to its end ({listings} listings, verify ended {ended:?}):\n{}",
        calls(&directory)
    );

    fs::write(directory.join("ps-count"), "0")?;
    fs::write(directory.join("ps-hold-at"), listings.to_string())?;
    fs::write(directory.join("npm-mode"), "wait")?;
    let runtime = DockerRuntime::new(None, None).with_package_cache(cache.clone());
    let request = github_start()?;
    let holding = directory.join("ps-holding");
    let pass = docker::verify_package_cache(&cache);
    let start = async {
        if !wait_for(&holding, Duration::from_secs(15)).await {
            return None;
        }
        let began = Instant::now();
        let response = runtime.call(request).await;
        Some((response, began.elapsed()))
    };
    let (verified, started) =
        tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(pass, start) })
            .await
            .with_context(|| {
                format!(
                    "the pass and the Start did not end within 60 s:\n{}",
                    calls(&directory)
                )
            })?;
    let (response, took) = started.with_context(|| {
        format!(
            "the second pass did not list the runners {listings} times:\n{}",
            calls(&directory)
        )
    })?;
    ensure!(is_succeeded(&response), "the Start failed: {response:?}");
    ensure!(
        took < Duration::from_secs(5),
        "a Start that began waiting while the pass listed the runners before npm cache verify took {took:?} to get the lock:\n{}",
        calls(&directory)
    );
    ensure!(verified.is_ok(), "the second pass failed: {verified:?}");
    if lines(&directory.join("npm-runs")).len() > 1 {
        let ended = fs::read_to_string(directory.join("npm-ended")).unwrap_or_default();
        ensure!(
            ended.trim() != "self",
            "the verify ran to its end with a Start waiting"
        );
    }
    Ok(())
}

/// The PR-Agent review of #307: a job may replace the Cargo home with a link. The walk then
/// answers nothing (and the deletion container, which mounts the home, never runs), even when the
/// link leads to crates that would fail their check.
#[test]
fn a_cargo_home_replaced_by_a_link_is_never_walked() -> Result<()> {
    let scratch_temp = scratch("gridops-crate-link")?;
    let scratch_dir = scratch_temp.path();
    let result = (|| -> Result<()> {
        let target = scratch_dir.join("elsewhere");
        write_crate(&target, "serde", "1.0.200", b"not the registry bytes")?;
        let home = scratch_dir.join("cargo");
        std::os::unix::fs::symlink(&target, &home)?;
        ensure!(
            !sorted(&evictions_within(&target, Duration::from_secs(10))?).is_empty(),
            "the target itself holds a crate that fails its check"
        );
        let found = evictions_within(&home, Duration::from_secs(10))?;
        ensure!(
            found.is_empty(),
            "a linked Cargo home was walked: {:?}",
            sorted(&found)
        );
        Ok(())
    })();
    make_writable(scratch_dir);
    result
}

/// #391: a container job gets the package cache from the same list a runner container gets with
/// `-e`, so the two can never drift apart.
#[test]
fn a_container_job_gets_exactly_the_variables_a_runner_gets() -> Result<()> {
    let scratch = scratch("job-env")?;
    let cache = PackageCache::new(scratch.path().to_path_buf(), PLENTY);
    let from_args: Vec<String> = cache
        .runner_args()
        .windows(2)
        .filter(|pair| pair[0] == "-e")
        .map(|pair| pair[1].clone())
        .collect();
    let from_env: Vec<String> = cache
        .job_env()
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    ensure!(
        from_args == from_env,
        "runner: {from_args:?}\njob: {from_env:?}"
    );
    ensure!(
        !from_env
            .iter()
            .any(|variable| variable.contains("COMPOSER_CACHE_VCS_DIR")
                || variable.starts_with("COMPOSER_CACHE_DIR=")),
        "Composer's vcs/ must stay in each job's own home: {from_env:?}"
    );
    Ok(())
}

/// #391: a `package-cache` of the agent's own that cannot be written is an error, and the cache is
/// kept: only a folder another user owns (one the Docker daemon made as root) is moved aside.
#[test]
fn an_unwritable_cache_folder_of_the_agents_own_is_kept() -> Result<()> {
    if Command::new("id").arg("-u").output()?.stdout == b"0\n" {
        // Root writes anything, so the folder cannot be made unwritable here.
        return Ok(());
    }
    let scratch = scratch("unwritable")?;
    let state = scratch.path().to_path_buf();
    let root = state.join("package-cache");
    fs::create_dir(&root)?;
    fs::write(root.join("kept"), "x")?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o555))?;
    let prepared = PackageCache::new(state.clone(), PLENTY).prepare();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755))?;
    ensure!(
        prepared.is_err(),
        "an unwritable folder of our own is an error"
    );
    ensure!(root.join("kept").is_file(), "and the cache is kept");
    let aside = fs::read_dir(&state)?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("package-cache.emptying-")
        })
        .count();
    ensure!(aside == 0, "nothing is moved aside");
    Ok(())
}

/// #391: the Composer half of the integrity pass evicts an archive cut short, metadata that is
/// not JSON and anything that is not a plain file or folder where Composer writes one, never
/// follows a link, and keeps good files, other archives and temporary files.
#[test]
fn composer_entries_that_fail_their_check_are_evicted_and_links_are_never_followed() -> Result<()> {
    let scratch = scratch("composer")?;
    let root = scratch.path().join("composer");
    let package = root.join("files/drupal/core");
    fs::create_dir_all(&package)?;
    let good = zip_bytes(b"");
    fs::write(package.join("good.zip"), &good)?;
    fs::write(package.join("commented.zip"), zip_bytes(b"a comment"))?;
    fs::write(package.join("short.zip"), &good[..good.len() - 10])?;
    fs::write(package.join("empty.zip"), b"")?;
    fs::write(package.join("other.tar"), b"not checked")?;
    fs::write(package.join(".tmp-download.zip"), b"in progress")?;
    fs::create_dir(package.join("a-folder"))?;
    let outside = scratch.path().join("outside.zip");
    fs::write(&outside, &good)?;
    std::os::unix::fs::symlink(&outside, package.join("link.zip"))?;
    fs::write(
        root.join("files/drupal/stray"),
        b"a file where a package folder belongs",
    )?;
    std::os::unix::fs::symlink(scratch.path(), root.join("files/linked-vendor"))?;
    let repository = root.join("repo/https---packages.drupal.org-8");
    fs::create_dir_all(&repository)?;
    fs::write(repository.join("packages.json"), br#"{"packages":[]}"#)?;
    fs::write(repository.join("provider-drupal~group.json"), b"{\"cut\": ")?;
    fs::write(repository.join("notes.txt"), b"kept")?;

    let mut evicted: Vec<(String, composer::Reason, u64)> = composer::evictions(&root)
        .into_iter()
        .map(|eviction| {
            (
                eviction.path.display().to_string(),
                eviction.reason,
                eviction.bytes,
            )
        })
        .collect();
    evicted.sort_by(|left, right| left.0.cmp(&right.0));
    let short = (good.len() - 10) as u64;
    ensure!(
        evicted
            == [
                (
                    "files/drupal/core/a-folder".to_owned(),
                    composer::Reason::Unexpected,
                    0
                ),
                (
                    "files/drupal/core/empty.zip".to_owned(),
                    composer::Reason::NotAZip,
                    0
                ),
                (
                    "files/drupal/core/link.zip".to_owned(),
                    composer::Reason::Unexpected,
                    0
                ),
                (
                    "files/drupal/core/short.zip".to_owned(),
                    composer::Reason::NotAZip,
                    short
                ),
                (
                    "files/drupal/stray".to_owned(),
                    composer::Reason::Unexpected,
                    37
                ),
                (
                    "files/linked-vendor".to_owned(),
                    composer::Reason::Unexpected,
                    0
                ),
                (
                    "repo/https---packages.drupal.org-8/provider-drupal~group.json".to_owned(),
                    composer::Reason::NotJson,
                    8
                ),
            ],
        "evictions: {evicted:#?}"
    );
    ensure!(outside.is_file(), "a link's target is never touched");

    // Checked again under the lock, every candidate that still fails is kept, the stray file at a
    // folder level and the links included; one fixed since, or one whose folders changed, is not.
    let candidates = composer::evictions(&root);
    fs::write(package.join("short.zip"), &good)?;
    fs::remove_file(root.join("files/drupal/stray"))?;
    fs::create_dir(root.join("files/drupal/stray"))?;
    let mut rechecked: Vec<String> = composer::recheck(&root, &candidates)
        .into_iter()
        .map(|eviction| eviction.path.display().to_string())
        .collect();
    rechecked.sort();
    ensure!(
        rechecked
            == [
                "files/drupal/core/a-folder",
                "files/drupal/core/empty.zip",
                "files/drupal/core/link.zip",
                "files/linked-vendor",
                "repo/https---packages.drupal.org-8/provider-drupal~group.json",
            ],
        "rechecked: {rechecked:#?}"
    );
    let moved = scratch.path().join("moved-core");
    fs::rename(&package, &moved)?;
    std::os::unix::fs::symlink(&moved, &package)?;
    let through_link = composer::recheck(&root, &candidates);
    ensure!(
        !through_link
            .iter()
            .any(|eviction| eviction.path.starts_with("files/drupal/core")),
        "a candidate under a folder that is now a link is dropped: {through_link:#?}"
    );
    ensure!(
        composer::evictions(&scratch.path().join("missing")).is_empty(),
        "a missing Composer folder has nothing to evict"
    );
    Ok(())
}

/// The smallest zip: no entries, only the end-of-central-directory record, with `comment`.
fn zip_bytes(comment: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0x50, 0x4b, 0x05, 0x06];
    bytes.extend([0; 16]);
    bytes.extend(u16::try_from(comment.len()).unwrap_or(0).to_le_bytes());
    bytes.extend(comment);
    bytes
}

/// #391: the Composer half of the pass deletes what still fails its check in one throwaway
/// container that bind-mounts the cache's `composer/` folder read-write, with `rm -rf` as its
/// entrypoint and the paths after `--`; good files and a file fixed since the walk are kept.
#[tokio::test]
async fn the_pass_deletes_composer_evictions_in_one_container_mounting_composer() -> Result<()> {
    let Some(directory) =
        stand_in("the_pass_deletes_composer_evictions_in_one_container_mounting_composer")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    fs::create_dir(&state)?;
    let cache = PackageCache::new(state.clone(), PLENTY);
    start_with(&cache).await?;
    let composer_root = cache.root().join("composer");
    let package = composer_root.join("files/drupal/core");
    fs::create_dir_all(&package)?;
    let good = zip_bytes(b"");
    fs::write(package.join("good.zip"), &good)?;
    fs::write(package.join("short.zip"), &good[..good.len() - 4])?;
    fs::write(composer_root.join("files/drupal/stray"), b"not a folder")?;
    let repository = composer_root.join("repo/packagist");
    fs::create_dir_all(&repository)?;
    fs::write(repository.join("packages.json"), b"{}")?;
    fs::write(repository.join("cut.json"), b"{\"a\": ")?;
    // Bad when walked, fixed by the time the pass holds its lock and lists the runners.
    fs::write(repository.join("fixed.json"), b"[")?;
    let hook = directory.join("ps-hook");
    fs::write(
        &hook,
        format!(
            "#!/usr/bin/env bash\nprintf '[]' > '{}'\n",
            repository.join("fixed.json").display()
        ),
    )?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    fs::write(directory.join("ps-output"), "")?;

    let verified = docker::verify_package_cache(&cache).await;
    ensure!(verified.is_ok(), "the pass failed: {verified:?}");
    let deletions = lines(&directory.join("delete-runs")).len();
    ensure!(
        deletions == 1,
        "one throwaway container must delete the Composer evictions, not {deletions}:\n{}",
        calls(&directory)
    );
    let args = nul_args(&directory.join("delete-run-args"))?;
    let image_at = single_position(&args, IMAGE)?;
    let (before, rest) = args.split_at(image_at);
    let after = &rest[1..];
    ensure!(
        flag_value(before, "--entrypoint").is_some_and(|program| program == "rm"),
        "rm must be the entrypoint: {args:?}"
    );
    let mounted = mounts(before);
    ensure!(mounted.len() == 1, "exactly one mount: {args:?}");
    let fields = mount_fields(&mounted[0]);
    ensure!(
        mount_field(&fields, &["type"]) == Some("bind")
            && mount_field(&fields, &["source", "src"]) == composer_root.to_str()
            && !fields
                .iter()
                .any(|(key, _)| *key == "readonly" || *key == "ro"),
        "the mount must be the cache's composer/ folder, read-write: {}",
        mounted[0]
    );
    let dashes = after
        .iter()
        .position(|arg| arg == "--")
        .with_context(|| format!("the paths must come after --: {args:?}"))?;
    ensure!(after[..dashes] == ["-rf"], "rm -rf before --: {args:?}");
    let mut deleted: Vec<&str> = after[dashes + 1..].iter().map(String::as_str).collect();
    deleted.sort_unstable();
    ensure!(
        deleted
            == [
                "files/drupal/core/short.zip",
                "files/drupal/stray",
                "repo/packagist/cut.json"
            ],
        "the paths after --, relative to the mount's working directory: {deleted:?}"
    );
    for gone in [
        "files/drupal/core/short.zip",
        "files/drupal/stray",
        "repo/packagist/cut.json",
    ] {
        ensure!(!composer_root.join(gone).exists(), "{gone} must be deleted");
    }
    for kept in [
        "files/drupal/core/good.zip",
        "repo/packagist/packages.json",
        "repo/packagist/fixed.json",
    ] {
        ensure!(composer_root.join(kept).is_file(), "{kept} must be kept");
    }
    Ok(())
}

/// #391: the paths of one deletion stay within 256 KiB; the rest are counted as not covered and
/// wait for the next pass.
#[test]
fn composer_deletion_paths_stop_at_the_argument_limit() {
    let long = "x".repeat(1000);
    let evictions: Vec<composer::Eviction> = (0..400)
        .map(|index| composer::Eviction {
            path: PathBuf::from(format!("files/vendor/package/{index}-{long}.zip")),
            reason: composer::Reason::NotAZip,
            bytes: 1,
        })
        .collect();
    let (paths, covered) = composer::deletion_paths(&evictions);
    let total: usize = paths.iter().map(|path| path.len() + 1).sum();
    assert_eq!(paths.len(), covered);
    assert!(
        covered > 0 && covered < evictions.len(),
        "covered {covered}"
    );
    assert!(total <= 256 * 1024, "total {total}");
    assert_eq!(paths[0], evictions[0].path.to_string_lossy());
    let (few, all) = composer::deletion_paths(&evictions[..3]);
    assert_eq!((few.len(), all), (3, 3));
}
