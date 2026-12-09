//! The shared host package cache (#298): a `<state dir>/package-cache` that every GitHub runner
//! container gets at `/gridops-cache`, with `npm_config_cache`, `CARGO_HOME` and
//! `GRIDOPS_HOST_CACHE` pointing its jobs at it, and an hourly check that empties it when it is
//! over its limit and no runner runs.
//!
//! The Docker side is driven against a stand-in `docker` CLI (its own here, so this file merges
//! cleanly with #297's changes to `tests/docker_runtime.rs`). The stand-in records every call,
//! the `docker create` arguments, and whether the cache's folders existed when the container was
//! created; it answers `ps` from a file the test writes, and it plays the throwaway container that
//! empties a folder (`run … <folder>:/w … find /w -mindepth 1 -delete`) by emptying that folder,
//! but only inside the test's state directory.

use std::{
    fmt::Write as _,
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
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
    package_cache::{self, PackageCache},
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

/// A `docker` CLI for one runner container. Files beside it: `calls` (every call, one line),
/// `create-args` (the last `docker create`, NUL-separated), `cache-at-create` (`ready` or
/// `missing` for each `--mount` source, by whether its `npm/` and `cargo/` existed at that
/// create), `run-args` (the last `docker run`, NUL-separated), `ps-output` (what `ps` prints),
/// `marker` (what `logs` prints), `state-dir` (the only tree `run` may empty) and `unsupported`.
const STAND_IN: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "$*" >> "$d/calls"
cmd=$1; shift
if [ "$cmd" = container ]; then cmd=$1; shift; fi
source_of() { printf '%s\n' "$1" | tr ',' '\n' | sed -n -e 's/^source=//p' -e 's/^src=//p'; }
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
  rm|kill|stop) echo "${!#}" ;;
  ps|ls) cat "$d/ps-output" 2>/dev/null ;;
  run)
    printf '%s\0' "$@" > "$d/run-args"
    state=$(cat "$d/state-dir")
    prev=; src=
    for a in "$@"; do
      case "$prev" in
        -v|--volume) case "$a" in *:/w|*:/w:*) src=${a%%:/w*} ;; esac ;;
        --mount) case ",$a," in *,target=/w,*|*,dst=/w,*|*,destination=/w,*) src=$(source_of "$a") ;; esac ;;
      esac
      prev=$a
    done
    case "$src" in
      "$state"/?*) chmod -R u+w "$src" && find "$src" -mindepth 1 -delete ;;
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
    let directory =
        std::env::temp_dir().join(format!("gridops-package-cache-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&directory)?;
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
    fs::remove_dir_all(&directory)?;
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
        "-e" | "--env" => ["npm_config_cache=", "CARGO_HOME=", "GRIDOPS_HOST_CACHE="]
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
        "npm_config_cache",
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
                "GRIDOPS_HOST_CACHE=on",
                "npm_config_cache=/gridops-cache/npm",
            ],
        "the runner must get exactly the three cache variables: {variables:?}"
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
    for (name, folder) in [("npm_config_cache", "npm"), ("CARGO_HOME", "cargo")] {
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
        "npm_config_cache",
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
    for folder in [root.clone(), root.join("npm"), root.join("cargo")] {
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
    let scratch =
        std::env::temp_dir().join(format!("gridops-cargo-share-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&scratch)?;
    let result = concurrent_fetches(&scratch);
    make_writable(&scratch);
    fs::remove_dir_all(&scratch)?;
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
