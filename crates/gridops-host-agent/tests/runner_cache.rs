//! The verified runner cache (#299): action archives a GitHub runner reads from
//! `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`, a tool store whose units each runner gets bind-mounted
//! read-only into its `RUNNER_TOOL_CACHE` (#365: nothing is copied at Prepare), and the hourly
//! verify-and-prune pass, all under `<state dir>/runner-cache`.
//!
//! The tool store's layout (#365, the brief's amendment, A findings 10 and 12), fixed by these
//! tests: one unit per `<tool>/<version>/<arch>`, the folder `tools/store/<tool>/<version>/<arch>.unit/`
//! holding `<arch>/` (the tool's files) and `<arch>.complete` (the marker `@actions/tool-cache`
//! checks), with its manifest `<arch>.unit.sha256` beside it. `<arch>` is named as Node's
//! `os.arch()` names it (`x64`, `arm64`). Start mounts each unit of the host's arch that has a
//! manifest read-only at `<root>/<tool>/<version>`: `<root>` is `/gridops-runner-cache/tools` for a
//! runner that does not share the Docker socket and `<work folder>/_tool` for one that does. The
//! agent makes each mount point itself (mode 0777) before `docker create`, so the host's view of
//! the tool cache, which a container job sees, holds only empty, writable folders and no marker.
//!
//! The Docker side is driven against a stand-in `docker` CLI (its own, so this file merges cleanly
//! with the other Docker tests). The stand-in records every call, the last `docker create`'s
//! arguments and, for each `--mount`, what its source held at that moment. It plays one runner
//! container: `start` makes, as Docker does, an empty mount point in a mount's source for each
//! mount nested under its target (when the agent made none), `inspect` answers from files the test
//! writes, `cp` copies out of a fake container file system (and fails once the container is
//! removed, as Docker does), `rm` records what the container's mount sources held at that moment,
//! `ps` lists containers from a file (all states only with `-a`, and each one's mount sources from
//! `mounts/<environment>` for `{{.Mounts}}`), and `run` plays the throwaway containers that empty a
//! folder inside the test's state directory or make it readable (running the agent's own script
//! on it). A runner that shares the socket keeps its folders at fixed host paths the tests cannot
//! write, so its Start is checked through `RunnerCache::runner_args(_, true)` here and its mount
//! points on disk in `src/runner_cache/tests.rs`.
//!
//! Every cache here builds archives from a `file://` upstream that does not exist, so nothing ever
//! reaches the network.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, anyhow, ensure};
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
            primitives::{ImageReference, WireTimestamp},
        },
    },
    provisioning::GITLAB_READY_MARKER,
};
use gridops_host_agent::{
    docker::{self, DockerRuntime},
    helper::{Bootstrap, HelperRequest, HelperResponse, RuntimeHelper},
    runner_cache::{self, ActionRef, RunnerCache, WorkerLog},
};
use serde_json::json;
use sha2::{Digest as _, Sha256};

/// The runner image every Start here names.
const IMAGE: &str = "registry.example/pl-runner:pinned";
const SOCKET: &str = "/var/run/docker.sock";
/// Where a runner sees the action archives, read-only.
const ACTIONS_TARGET: &str = "/gridops-runner-cache/actions";
/// Where a runner sees its own tool cache.
const TOOLS_TARGET: &str = "/gridops-runner-cache/tools";
/// The label of the agent's containers and of its overlay volumes (#377).
const LABEL: &str = "io.gridops.fleet.environment";
/// The default cap (10 GB): far above anything a test writes.
const PLENTY: u64 = 10 * 1024 * 1024 * 1024;
const MIB: usize = 1024 * 1024;
const MIB_BYTES: u64 = 1024 * 1024;
const STAND_IN_VAR: &str = "STAND_IN_RUNNER_CACHE_DOCKER";
/// The id the stand-in gives the one container it creates.
const CONTAINER_ID: &str = "fake-container-id";
/// pl-runner's working directory, where its runner writes `_diag`.
const WORKING_DIR: &str = "/actions-runner";

const SHA_A: &str = "08c6903cd8c0fde910a37f88322edcfb5dd907a8";
const SHA_B: &str = "49933ea5288caeca8642d1e84afbd3f7d6820020";
const SHA_C: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA_D: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// A `docker` CLI for one runner container. Files beside it: `calls` (every call, one line),
/// `create-args` (the last `docker create`, NUL-separated), `mounts-at-create` (for each `--mount`
/// of that create, `MOUNT <target>` and then what its source held, one `  <relative path>` per
/// line, or `  !missing`), `fail-create` (when present, `create` fails), `environment` (the
/// container's environment label), `inspect-mounts` (what a `.Mounts` template prints: the image,
/// then one mount source per line), `container/` (the container's file system, for `cp`),
/// `removed` (written by `rm`), `written-at-exit` (a relative path that `rm` writes, in each mount
/// source that has its folder, as the job's last write before its container ends), `ps-output`
/// (`<status> <environment>` per container), `mounts/<environment>` (the bind-mount sources of that
/// environment's container, one per line, for the hourly pass's listing; the container's id is
/// `id-<environment>`), `state-dir` (the only tree `run` may empty), `marker` (what `logs` prints)
/// and `unsupported`. `start` creates, as Docker does, an empty mount point (mode 0555) in a
/// mount's source for each mount nested under its target, when the agent did not make one.
const STAND_IN: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "$*" >> "$d/calls"
cmd=$1; shift
if [ "$cmd" = container ]; then cmd=$1; shift; fi
field_of() { printf '%s\n' "$2" | tr ',' '\n' | sed -n -e "s/^$1=//p"; }
source_of() { field_of source "$1"; field_of src "$1"; }
target_of() { field_of target "$1"; field_of dst "$1"; field_of destination "$1"; }
listing() { (cd "$1" && find . -mindepth 1 | sed 's|^\./|  |' | LC_ALL=C sort); }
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
    # The containers `ps` lists (`id-<environment>`): their mounts, for the hourly pass's listing.
    ids=(); fmt=; prev=
    for a in "$@"; do
      case "$a" in id-*) ids+=("$a") ;; --format=*) fmt=${a#--format=} ;; esac
      case "$prev" in -f|--format) fmt=$a ;; esac
      prev=$a
    done
    if [ "${#ids[@]}" -gt 0 ]; then
      json=; sep=
      for id in "${ids[@]}"; do
        environment=${id#id-}
        status=$(awk -v e="$environment" '$2 == e { print $1 }' "$d/ps-output" 2>/dev/null)
        if [ -z "$status" ]; then echo "Error: No such object: $id" >&2; exit 1; fi
        sources=(); [ -f "$d/mounts/$environment" ] && mapfile -t sources < "$d/mounts/$environment"
        mounts=; msep=
        for src in "${sources[@]}"; do
          [ -n "$src" ] || continue
          mounts="$mounts$msep{\"Type\":\"bind\",\"Source\":\"$src\",\"Destination\":\"$src\",\"RW\":true}"; msep=,
        done
        case "$fmt" in
          '') json="$json$sep{\"Id\":\"$id\",\"Config\":{\"Image\":\"registry.example/pl-runner:pinned\",\"Labels\":{\"io.gridops.fleet.environment\":\"$environment\"}},\"State\":{\"Status\":\"$status\"},\"Mounts\":[$mounts]}"; sep=, ;;
          *'json .Mounts'*) echo "[$mounts]" ;;
          *.Source*)
            case "$fmt" in *Config.Image*) echo registry.example/pl-runner:pinned ;; esac
            for src in "${sources[@]}"; do [ -n "$src" ] && echo "$src"; done ;;
          *) printf '%s\n' "inspect $*" >> "$d/unsupported"; echo "stand-in docker: unsupported inspect format $fmt" >&2; exit 2 ;;
        esac
      done
      [ -n "$fmt" ] || echo "[$json]"
      exit 0
    fi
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
    if [ -e "$d/fail-create" ]; then echo "Error response from daemon: stand-in create failure" >&2; exit 1; fi
    printf '%s\0' "$@" > "$d/create-args"
    : > "$d/mounts-at-create"
    prev=
    for a in "$@"; do
      if [ "$prev" = --mount ]; then
        src=$(source_of "$a" | head -n 1); dst=$(target_of "$a" | head -n 1)
        # An overlay volume (#377) has no source: what it shows is its lower folder.
        [ -n "$src" ] || src=$(printf '%s\n' "$a" | tr ',"' '\n\n' | sed -n -e "s/^volume-opt=o=lowerdir=//p" | head -n 1)
        echo "MOUNT $dst" >> "$d/mounts-at-create"
        if [ -d "$src" ]; then listing "$src" >> "$d/mounts-at-create"; else echo '  !missing' >> "$d/mounts-at-create"; fi
      fi
      prev=$a
    done
    rm -f "$d/removed"
    echo fake-container-id ;;
  start)
    # As Docker does: an empty mount point in a mount's source for each mount nested under its
    # target (root-owned 0755 on a real host; 0555 here, where the agent is not root). Docker sets
    # the mounts up before the container runs, and production's feed_secret kills this process
    # right after closing its stdin, so the mount points are made before stdin is read.
    if [ -f "$d/create-args" ]; then
      mapfile -d '' args < "$d/create-args"
      srcs=(); dsts=(); prev=
      for a in "${args[@]}"; do
        if [ "$prev" = --mount ]; then srcs+=("$(source_of "$a" | head -n 1)"); dsts+=("$(target_of "$a" | head -n 1)"); fi
        prev=$a
      done
      for i in "${!dsts[@]}"; do
        for j in "${!dsts[@]}"; do
          case "${dsts[$j]}" in
            "${dsts[$i]}"/?*)
              point="${srcs[$i]}/${dsts[$j]#"${dsts[$i]}"/}"
              if [ -d "${srcs[$i]}" ] && [ ! -e "$point" ]; then mkdir -p "$point" && chmod 0555 "$point"; fi ;;
          esac
        done
      done
    fi
    cat > /dev/null ;;
  logs) cat "$d/marker" 2>/dev/null ;;
  kill|stop) echo "${!#}" ;;
  rm)
    if [ -f "$d/inspect-mounts" ] && [ -f "$d/written-at-exit" ]; then
      late=$(cat "$d/written-at-exit")
      tail -n +2 "$d/inspect-mounts" | while IFS= read -r src; do
        if [ -n "$src" ] && [ -d "$src/$(dirname "$late")" ]; then printf 'written as the job ended\n' > "$src/$late"; fi
      done
    fi
    touch "$d/removed"
    echo "${!#}" ;;
  cp)
    pos=()
    for a in "$@"; do case "$a" in -) pos+=("$a") ;; -*) ;; *) pos+=("$a") ;; esac; done
    src=${pos[0]}; dst=${pos[1]}
    case "$src" in
      *:*) ;;
      *) echo "stand-in docker: only copies out of the container: $*" >&2; exit 2 ;;
    esac
    if [ -e "$d/removed" ]; then echo "Error response from daemon: No such container: ${src%%:*}" >&2; exit 1; fi
    path=${src#*:}
    from="$d/container$path"
    if [ ! -e "$from" ]; then echo "Error response from daemon: Could not find the file $path in container ${src%%:*}" >&2; exit 1; fi
    printf '%s\n' "$path" >> "$d/copied"
    if [ "$dst" = - ]; then tar -C "$(dirname "$from")" -cf - "$(basename "$from")"; else cp -a "$from" "$dst"; fi ;;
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
        *Mounts*)
          sources=$( [ -f "$d/mounts/$environment" ] && grep -v '^$' "$d/mounts/$environment" | paste -sd, - )
          line=${fmt//'{{.Mounts}}'/$sources}
          line=${line//'{{.Label "io.gridops.fleet.environment"}}'/$environment}
          line=${line//'{{.Labels}}'/io.gridops.fleet.environment=$environment}
          line=${line//'{{.ID}}'/id-$environment}
          line=${line//'{{.Names}}'/gridops-$environment}
          line=${line//'{{.State}}'/$status}
          printf '%b\n' "$line" ;;
        *Labels*) echo "io.gridops.fleet.environment=$environment" ;;
        *Label*) echo "$environment" ;;
        *) echo "id-$environment" ;;
      esac
    done < "$d/ps-output" ;;
  run)
    printf '%s\0' "$@" > "$d/run-args"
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
        .prefix("gridops-runner-cache-")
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

/// A temporary folder for a test that needs no Docker, removed when it is dropped: its path, and
/// the guard that removes it.
struct Scratch(
    PathBuf,
    #[expect(dead_code, reason = "held only to remove the folder on drop")] tempfile::TempDir,
);

impl Scratch {
    fn new(tag: &str) -> Result<Self> {
        let folder = tempfile::Builder::new()
            .prefix(&format!("gridops-runner-cache-{tag}-"))
            .tempdir()?;
        Ok(Self(folder.path().to_path_buf(), folder))
    }
}

impl Drop for Scratch {
    /// Runs before the guard drops, so the guard can remove what the test made read-only.
    fn drop(&mut self) {
        make_writable(&self.0);
    }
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

/// A runner cache under `state` that can never reach the network: its upstream for action
/// archives is a `file://` folder that does not exist.
fn offline_cache(state: &Path, max_bytes: u64) -> RunnerCache {
    RunnerCache::new(state.to_path_buf(), max_bytes)
        .with_upstream(format!("file://{}/no-upstream", state.display()))
}

fn new_environment() -> Result<PreparedEnvironmentId> {
    Ok(PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?)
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

/// An ephemeral GitHub runner that does not share the Docker socket.
fn github_prepared() -> Result<PrepareEnvironment> {
    prepared(
        CiTarget::GithubRepository {
            installation_id: ExternalId::new(1)?,
            repository_id: ExternalId::new(1)?,
        },
        false,
    )
}

fn github_prepare(environment: PreparedEnvironmentId) -> Result<HelperRequest> {
    Ok(HelperRequest {
        environment_id: Some(environment),
        docker_socket: false,
        prepared: None,
        bootstrap: None,
        operation: AgentOperation::PrepareEnvironment(github_prepared()?),
    })
}

fn start_request(
    environment: PreparedEnvironmentId,
    prepared: PrepareEnvironment,
    bootstrap: String,
) -> Result<HelperRequest> {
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

fn github_start(environment: PreparedEnvironmentId) -> Result<HelperRequest> {
    start_request(
        environment,
        github_prepared()?,
        json!({"kind": "github_jit", "jit_config": "jit-token"}).to_string(),
    )
}

/// A GitLab runner (which always shares the socket).
fn gitlab_start() -> Result<HelperRequest> {
    start_request(
        new_environment()?,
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

/// What each `--mount` source of the last `docker create` held when it ran, by mount target:
/// `None` when the source did not exist.
fn mounts_at_create(directory: &Path) -> Result<BTreeMap<String, Option<Vec<String>>>> {
    let text = fs::read_to_string(directory.join("mounts-at-create"))
        .context("no container was created")?;
    let mut mounts: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let mut current = None;
    for line in text.lines() {
        if let Some(target) = line.strip_prefix("MOUNT ") {
            mounts.insert(target.to_owned(), Some(Vec::new()));
            current = Some(target.to_owned());
        } else if let Some(entry) = line.strip_prefix("  ") {
            let target = current.clone().context("a listing line before any mount")?;
            if entry == "!missing" {
                mounts.insert(target, None);
            } else if let Some(Some(entries)) = mounts.get_mut(&target) {
                entries.push(entry.to_owned());
            }
        }
    }
    Ok(mounts)
}

/// Plays Docker's answer to Cleanup's `inspect` of the container the last Start created: the
/// image, then the source of each of its bind mounts.
fn inspect_like_docker(
    directory: &Path,
    created: &[String],
    environment: PreparedEnvironmentId,
) -> Result<()> {
    let mut answer = format!("{IMAGE}\n");
    for pair in created.windows(2) {
        match pair[0].as_str() {
            "--mount" => {
                let fields = mount_fields(&pair[1]);
                if let Some(source) = mount_field(&fields, &["source", "src"]) {
                    answer.push_str(source);
                    answer.push('\n');
                }
            }
            "-v" | "--volume" => {
                if let Some((source, _)) = pair[1].split_once(':') {
                    answer.push_str(source);
                    answer.push('\n');
                }
            }
            _ => {}
        }
    }
    fs::write(directory.join("inspect-mounts"), answer)?;
    fs::write(directory.join("environment"), environment.to_string())?;
    Ok(())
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

fn is_read_only(fields: &[(&str, &str)]) -> bool {
    fields
        .iter()
        .any(|(key, value)| (*key == "readonly" || *key == "ro") && *value != "false")
}

/// The `-e` variables and `--mount` values among `args`.
fn variables_and_mounts(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut variables = Vec::new();
    let mut mounts = Vec::new();
    for pair in args.windows(2) {
        match pair[0].as_str() {
            "-e" | "--env" => variables.push(pair[1].clone()),
            "--mount" => mounts.push(pair[1].clone()),
            _ => {}
        }
    }
    (variables, mounts)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// `len` bytes that do not compress, the same for the same `seed`.
fn noise(seed: &str, len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len + 32);
    let mut counter = 0_u64;
    while bytes.len() < len {
        let mut hasher = Sha256::new();
        hasher.update(seed.as_bytes());
        hasher.update(counter.to_le_bytes());
        bytes.extend_from_slice(&hasher.finalize());
        counter += 1;
    }
    bytes.truncate(len);
    bytes
}

fn runner_cache_root(state: &Path) -> PathBuf {
    state.join("runner-cache")
}

fn archive_path(state: &Path, owner: &str, repo: &str, sha: &str) -> PathBuf {
    runner_cache_root(state)
        .join("actions")
        .join(format!("{owner}_{repo}"))
        .join(format!("{sha}.tar.gz"))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Writes an action archive holding `bytes`, with a `.sha256` record of `recorded` (the archive's
/// own hash for a good one) when there is one.
fn write_archive(
    state: &Path,
    (owner, repo, sha): (&str, &str, &str),
    bytes: &[u8],
    recorded: Option<&str>,
) -> Result<PathBuf> {
    let archive = archive_path(state, owner, repo, sha);
    fs::create_dir_all(archive.parent().context("an archive has a folder")?)?;
    fs::write(&archive, bytes)?;
    if let Some(recorded) = recorded {
        fs::write(with_suffix(&archive, ".sha256"), format!("{recorded}\n"))?;
    }
    Ok(archive)
}

/// A good archive of `len` bytes, last used `used` ago.
fn good_archive(
    state: &Path,
    action: (&str, &str, &str),
    len: usize,
    used: Duration,
) -> Result<PathBuf> {
    let bytes = noise(action.2, len);
    let archive = write_archive(state, action, &bytes, Some(&sha256_hex(&bytes)))?;
    let used_file = with_suffix(&archive, ".used");
    fs::write(&used_file, "")?;
    set_mtime(&used_file, ago(used)?)?;
    Ok(archive)
}

fn ago(elapsed: Duration) -> Result<SystemTime> {
    SystemTime::now()
        .checked_sub(elapsed)
        .context("a time before the epoch")
}

const fn days(count: u64) -> Duration {
    Duration::from_secs(count * 24 * 60 * 60)
}

fn set_mtime(path: &Path, when: SystemTime) -> Result<()> {
    fs::File::open(path)
        .with_context(|| format!("{} is missing", path.display()))?
        .set_modified(when)?;
    Ok(())
}

fn mtime(path: &Path) -> Result<SystemTime> {
    Ok(fs::metadata(path)
        .with_context(|| format!("{} is missing", path.display()))?
        .modified()?)
}

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::metadata(path)
        .with_context(|| format!("{} is missing", path.display()))?
        .permissions()
        .mode()
        & 0o777)
}

/// The host's arch as Node's `os.arch()` names it, which is how `@actions/tool-cache` names the
/// `<arch>` of `<tool>/<version>/<arch>`: the only arch Start mounts (A finding 12).
const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};
/// Another arch a job's tool cache may hold (`setup-node` with `architecture:`): stored, never
/// mounted.
const OTHER_ARCH: &str = if cfg!(target_arch = "aarch64") {
    "x64"
} else {
    "arm64"
};

/// Writes a finished `@actions/tool-cache` entry `<tool>/<version>/<host arch>` under `tool_cache`
/// (see [`write_tool_for`]).
fn write_tool(
    tool_cache: &Path,
    tool: &str,
    version: &str,
    len: usize,
    complete: bool,
) -> Result<PathBuf> {
    write_tool_for(tool_cache, tool, version, ARCH, len, complete)
}

/// Writes a finished `@actions/tool-cache` entry `<tool>/<version>/<arch>` under `tool_cache`: an
/// executable of `len` bytes, a data file, a relative link to the executable, and the
/// `<arch>.complete` marker when `complete`.
fn write_tool_for(
    tool_cache: &Path,
    tool: &str,
    version: &str,
    arch: &str,
    len: usize,
    complete: bool,
) -> Result<PathBuf> {
    let entry = tool_cache.join(tool).join(version).join(arch);
    fs::create_dir_all(entry.join("bin"))?;
    fs::create_dir_all(entry.join("lib"))?;
    let executable = entry.join("bin").join(tool);
    fs::write(&executable, noise(&format!("{tool}-{version}-{arch}"), len))?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    fs::write(
        entry.join("lib").join(format!("{tool}.txt")),
        format!("{tool} {version}\n"),
    )?;
    symlink(tool, entry.join("bin").join(format!("{tool}-alias")))?;
    if complete {
        fs::write(
            tool_cache
                .join(tool)
                .join(version)
                .join(format!("{arch}.complete")),
            "",
        )?;
    }
    Ok(entry)
}

/// `tools/store/<tool>/<version>`: the folder holding a version's units and their manifests.
fn store_version(state: &Path, tool: &str, version: &str) -> PathBuf {
    runner_cache_root(state)
        .join("tools/store")
        .join(tool)
        .join(version)
}

/// `tools/store/<tool>/<version>/<host arch>.unit`: the store unit, the one folder a runner
/// mounts read-only at `<root>/<tool>/<version>`, and the one folder the pass verifies and evicts.
fn store_unit(state: &Path, tool: &str, version: &str) -> PathBuf {
    store_version(state, tool, version).join(format!("{ARCH}.unit"))
}

/// The tool's files in its unit, `<arch>.unit/<arch>`: what harvest took from a job's
/// `<tool>/<version>/<arch>`.
fn store_entry(state: &Path, tool: &str, version: &str) -> PathBuf {
    store_unit(state, tool, version).join(ARCH)
}

/// The unit's manifest, `<arch>.unit.sha256`, beside the unit (A finding 10).
fn store_manifest(state: &Path, tool: &str, version: &str) -> PathBuf {
    with_suffix(&store_unit(state, tool, version), ".sha256")
}

/// A store entry in the layout before #365, `tools/store/<tool>/<version>/<host arch>/`, as busy
/// hosts have it on disk.
fn old_store_entry(state: &Path, tool: &str, version: &str) -> PathBuf {
    store_version(state, tool, version).join(ARCH)
}

/// Its manifest before #365, `<arch>.sha256`.
fn old_store_manifest(state: &Path, tool: &str, version: &str) -> PathBuf {
    store_version(state, tool, version).join(format!("{ARCH}.sha256"))
}

/// Writes `manifest` for the folder `entry` as the agent wrote a tool-store manifest before #365
/// (`verified_tree`): one line per folder (`d <path>`), file (`f <mode> <sha256> <path>`, the mode
/// in four octal digits) and link (`l <sha256 of its target> <path>`), sorted by path, after a
/// first line holding the SHA-256 of those lines.
fn write_old_manifest(entry: &Path, manifest: &Path) -> Result<()> {
    let mut lines = BTreeMap::new();
    let mut pending = vec![entry.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for child in fs::read_dir(&folder)? {
            let path = child?.path();
            let relative = path
                .strip_prefix(entry)?
                .to_str()
                .context("a test path is UTF-8")?
                .to_owned();
            let metadata = fs::symlink_metadata(&path)?;
            let line = if metadata.file_type().is_symlink() {
                let target = fs::read_link(&path)?;
                format!(
                    "l {} {relative}",
                    sha256_hex(target.as_os_str().as_encoded_bytes())
                )
            } else if metadata.is_dir() {
                pending.push(path.clone());
                format!("d {relative}")
            } else {
                format!(
                    "f {:04o} {} {relative}",
                    metadata.permissions().mode() & 0o777,
                    sha256_hex(&fs::read(&path)?)
                )
            };
            lines.insert(relative, line);
        }
    }
    let listing = lines.into_values().fold(String::new(), |mut text, line| {
        text.push_str(&line);
        text.push('\n');
        text
    });
    fs::write(
        manifest,
        format!("{}\n{listing}", sha256_hex(listing.as_bytes())),
    )?;
    Ok(())
}

/// A folder's identity (device, inode): what a bind mount of it keeps referring to, wherever the
/// folder is renamed on the same file system, and what a rename keeps and a copy does not.
fn identity(path: &Path) -> Result<(u64, u64)> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("{} is missing", path.display()))?;
    Ok((metadata.dev(), metadata.ino()))
}

/// The real folder under `root` (or `root` itself) whose identity is `wanted`, never following a
/// link.
fn folder_with_identity(root: &Path, wanted: (u64, u64)) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&next) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        if (metadata.dev(), metadata.ino()) == wanted {
            return Some(next);
        }
        if let Ok(entries) = fs::read_dir(&next) {
            pending.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
    None
}

/// The bytes of every file and link under `root` (folders count nothing); 0 when it is missing.
fn bytes_under(root: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![root.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&next) else {
            continue;
        };
        if metadata.is_dir() {
            if let Ok(entries) = fs::read_dir(&next) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        } else {
            total += metadata.len();
        }
    }
    total
}

/// Every path under `root`, folders included, relative and sorted; none when it is missing.
fn paths_under(root: &Path) -> Result<Vec<String>> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(Vec::new());
    }
    Ok(tree(root)?.into_keys().collect())
}

/// One `--mount` of a `docker create`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    kind: Option<String>,
    source: Option<String>,
    target: Option<String>,
    read_only: bool,
    /// For a volume: its `volume-opt` values (`type=overlay`, `o=lowerdir=…`), its
    /// `volume-label`, its driver and whether it has `volume-nocopy`.
    volume_opts: Vec<String>,
    volume_label: Option<String>,
    volume_driver: Option<String>,
    nocopy: bool,
}

/// The fields of a `--mount` value as Docker reads it, as CSV: a field in double quotes may hold
/// commas, and its quotes are not part of it.
fn csv_fields(value: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(String::new()),
            c => fields.last_mut().map_or((), |field| field.push(c)),
        }
    }
    fields
}

impl Mount {
    fn parse(value: &str) -> Self {
        let fields = mount_fields(value);
        let csv = csv_fields(value);
        let values = |key: &str| -> Vec<String> {
            csv.iter()
                .filter_map(|field| field.strip_prefix(&format!("{key}=")).map(str::to_owned))
                .collect()
        };
        Self {
            kind: mount_field(&fields, &["type"]).map(str::to_owned),
            source: mount_field(&fields, &["source", "src"]).map(str::to_owned),
            target: mount_field(&fields, &["target", "destination", "dst"]).map(str::to_owned),
            read_only: is_read_only(&fields),
            volume_opts: values("volume-opt"),
            volume_label: values("volume-label").into_iter().next(),
            volume_driver: values("volume-driver").into_iter().next(),
            nocopy: csv.iter().any(|field| field == "volume-nocopy"),
        }
    }

    /// The overlay option `key` (`lowerdir`, `upperdir`, `workdir`) of a volume.
    fn overlay_option(&self, key: &str) -> Option<String> {
        self.volume_opts
            .iter()
            .filter_map(|opt| opt.strip_prefix("o="))
            .flat_map(|o| o.split(','))
            .find_map(|option| option.strip_prefix(&format!("{key}=")).map(str::to_owned))
    }

    /// #377: `unit` at `target` through an overlay volume the daemon mounts: the local driver,
    /// `type=overlay`, `volume-nocopy`, the unit as its only lower folder, and its upper and work
    /// folders in the runner's overlay folder, `<runner-cache>/tools/overlays/<environment>/
    /// <tool>/<version>/{upper,work}`, labelled with that environment.
    fn is_unit_overlay(&self, unit: &Path, target: &str) -> bool {
        let Some((tool_version, environment)) = target
            .rsplitn(3, '/')
            .collect::<Vec<_>>()
            .get(..2)
            .map(|parts| {
                (
                    format!("{}/{}", parts[1], parts[0]),
                    self.volume_label.clone(),
                )
            })
        else {
            return false;
        };
        let Some(environment) = environment
            .and_then(|label| label.strip_prefix(&format!("{LABEL}=")).map(str::to_owned))
        else {
            return false;
        };
        let overlay = unit
            .ancestors()
            .find(|path| path.ends_with("tools"))
            .map(|tools| {
                tools
                    .join("overlays")
                    .join(&environment)
                    .join(&tool_version)
            });
        let Some(overlay) = overlay else {
            return false;
        };
        self.kind.as_deref() == Some("volume")
            && self.target.as_deref() == Some(target)
            && self.volume_driver.as_deref() == Some("local")
            && self.nocopy
            && self.volume_opts.iter().any(|opt| opt == "type=overlay")
            && self.volume_opts.iter().any(|opt| opt == "device=overlay")
            && self.overlay_option("lowerdir").as_deref() == unit.to_str()
            && self.overlay_option("upperdir").as_deref() == overlay.join("upper").to_str()
            && self.overlay_option("workdir").as_deref() == overlay.join("work").to_str()
    }
}

/// Of `args`, every `--mount` whose target is under `<root>/`, in order.
fn mounts_under(args: &[String], root: &str) -> Vec<Mount> {
    args.windows(2)
        .filter(|pair| pair[0] == "--mount")
        .map(|pair| Mount::parse(&pair[1]))
        .filter(|mount| {
            mount
                .target
                .as_deref()
                .is_some_and(|target| target.starts_with(&format!("{root}/")))
        })
        .collect()
}

/// Whether `needle` appears in `haystack` as one run of adjacent arguments.
fn contains_run(haystack: &[String], needle: &[String]) -> bool {
    needle.is_empty() || haystack.windows(needle.len()).any(|run| run == needle)
}

/// Harvests `tools` (each `(tool, version, arch)`, an executable of `len` bytes, complete) into
/// `cache`'s store the way Cleanup does, from a job's tool cache made under `scratch`. Answers how
/// many were stored.
async fn harvest_tools(
    cache: &RunnerCache,
    scratch: &Path,
    tools: &[(&str, &str, &str)],
    len: usize,
) -> Result<usize> {
    let job = scratch.join(format!("job-tools-{}", uuid::Uuid::new_v4().simple()));
    for (tool, version, arch) in tools {
        write_tool_for(&job, tool, version, arch, len, true)?;
    }
    let stored = cache
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    make_writable(&job);
    fs::remove_dir_all(&job)?;
    Ok(stored)
}

/// A runner's overlay folder: each unit's upper and work folders (#377).
fn runner_overlays(state: &Path, environment: PreparedEnvironmentId) -> PathBuf {
    runner_cache_root(state)
        .join("tools/overlays")
        .join(environment.to_string())
}

fn runner_tools(state: &Path, environment: PreparedEnvironmentId) -> PathBuf {
    runner_cache_root(state)
        .join("tools/runners")
        .join(environment.to_string())
}

/// What a tree holds, by relative path: what a verified copy must keep.
#[derive(Debug, PartialEq, Eq)]
enum Node {
    Folder,
    File { sha256: String, executable: bool },
    Link(PathBuf),
    Other,
}

fn tree(root: &Path) -> Result<BTreeMap<String, Node>> {
    let mut nodes = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in
            fs::read_dir(&folder).with_context(|| format!("{} is missing", folder.display()))?
        {
            let path = entry?.path();
            let relative = path.strip_prefix(root)?.to_string_lossy().into_owned();
            let metadata = fs::symlink_metadata(&path)?;
            let kind = metadata.file_type();
            let node = if kind.is_symlink() {
                Node::Link(fs::read_link(&path)?)
            } else if kind.is_dir() {
                pending.push(path.clone());
                Node::Folder
            } else if kind.is_file() {
                Node::File {
                    sha256: sha256_hex(&fs::read(&path)?),
                    executable: metadata.permissions().mode() & 0o100 != 0,
                }
            } else {
                Node::Other
            };
            nodes.insert(relative, node);
        }
    }
    Ok(nodes)
}

/// Every path under `root` that is not a folder, relative; none when `root` is missing.
fn files_under(root: &Path) -> Result<Vec<String>> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(Vec::new());
    }
    Ok(tree(root)?
        .into_iter()
        .filter(|(_, node)| *node != Node::Folder)
        .map(|(path, _)| path)
        .collect())
}

fn worker_log_line(action: &str) -> String {
    format!(
        "[2026-12-10 09:14:05Z INFO ActionManager] Check if action archive '{action}' already exists in cache directory '{ACTIONS_TARGET}'"
    )
}

/// A worker log, as a pl-runner `_diag/Worker_*.log` has it, in which the runner looked up
/// `actions` in the archive cache.
fn worker_log(actions: &[&str]) -> String {
    let mut log = String::from(
        "[2026-12-10 09:14:02Z INFO Worker] Version: 2.330.0\n[2026-12-10 09:14:02Z INFO Worker] Commit: f9900d8\n",
    );
    for action in actions {
        log.push_str(&worker_log_line(action));
        log.push('\n');
    }
    log.push_str("[2026-12-10 09:14:40Z INFO JobRunner] Job completed.\n");
    log
}

fn pairs(actions: &[ActionRef]) -> Vec<String> {
    let mut found: Vec<String> = actions
        .iter()
        .map(|action| format!("{}/{}@{}", action.owner, action.repo, action.sha))
        .collect();
    found.sort();
    found.dedup();
    found
}

/// AC1 and the brief's "opt-in with one agent setting": only `on` turns the runner cache on.
#[test]
fn only_the_value_on_turns_the_runner_cache_on() {
    assert!(runner_cache::enabled(Some("on")));
    for off in [None, Some(""), Some("off"), Some("0")] {
        assert!(
            !runner_cache::enabled(off),
            "{off:?} must leave the runner cache off"
        );
    }
}

/// AC1, and §1/§2's mounts: a runtime without the cache creates a GitHub runner exactly as today.
/// With it, the same Start adds only, before the image, the action archives read-only at
/// `/gridops-runner-cache/actions` with `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`, and the runner's own
/// tool folder (made at Start when Prepare made none, mode 0777) at `/gridops-runner-cache/tools`
/// with `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY`, every mount with `--mount`, every source
/// present at create. A GitLab runner gets none of it.
#[tokio::test]
async fn a_github_runner_gets_only_the_runner_cache_mounts_and_variables() -> Result<()> {
    let Some(directory) =
        stand_in("a_github_runner_gets_only_the_runner_cache_mounts_and_variables")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let environment = new_environment()?;
    let request = github_start(environment)?;
    let forbidden = [
        "/gridops-runner-cache",
        "runner-cache",
        "ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE",
        "RUNNER_TOOL_CACHE",
        "AGENT_TOOLSDIRECTORY",
    ];

    let plain = DockerRuntime::new(None, None).call(request.clone()).await;
    ensure!(is_succeeded(&plain), "plain start: {plain:?}");
    let plain = take_created(&directory);
    ensure!(!plain.is_empty(), "the plain start created no container");
    for name in forbidden {
        ensure!(
            !plain.iter().any(|arg| arg.contains(name)),
            "a runtime without the runner cache passed {name}: {plain:?}"
        );
    }

    let cache = offline_cache(&state, PLENTY);
    let cached = DockerRuntime::new(None, None)
        .with_runner_cache(cache.clone())
        .call(request)
        .await;
    ensure!(is_succeeded(&cached), "cached start: {cached:?}");
    let cached = take_created(&directory);
    let image_at = cached
        .iter()
        .position(|arg| arg == IMAGE)
        .with_context(|| format!("no image in {cached:?}"))?;
    let is_cache_pair = |flag: &str, value: &str| match flag {
        "-e" | "--env" => [
            "ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE=",
            "RUNNER_TOOL_CACHE=",
            "AGENT_TOOLSDIRECTORY=",
        ]
        .iter()
        .any(|name| value.starts_with(name)),
        "--mount" | "-v" | "--volume" => value.contains("gridops-runner-cache"),
        _ => false,
    };
    let (mut rest, mut variables, mut mounts) = (Vec::new(), Vec::new(), Vec::new());
    let mut index = 0;
    while index < cached.len() {
        let flag = &cached[index];
        match cached.get(index + 1) {
            Some(value) if index < image_at && is_cache_pair(flag, value) => {
                match flag.as_str() {
                    "--mount" => mounts.push(value.clone()),
                    "-e" | "--env" => variables.push(value.clone()),
                    // A `-v` would let the daemon create a missing source as root.
                    _ => anyhow::bail!(
                        "the runner cache must be mounted with --mount, not {flag} {value}"
                    ),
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
        "the runner cache changed more than its own arguments (or put them after the image)\nplain:  {plain:?}\ncached: {cached:?}"
    );
    variables.sort();
    ensure!(
        variables
            == [
                format!("ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE={ACTIONS_TARGET}"),
                format!("AGENT_TOOLSDIRECTORY={TOOLS_TARGET}"),
                format!("RUNNER_TOOL_CACHE={TOOLS_TARGET}"),
            ],
        "the runner must get exactly the three runner-cache variables: {variables:?}"
    );
    ensure!(
        mounts.len() == 2,
        "the runner must get exactly two runner-cache mounts: {mounts:?}"
    );
    let actions = runner_cache_root(&state).join("actions");
    let tools = runner_tools(&state, environment);
    for (target, source, read_only) in [
        (ACTIONS_TARGET, &actions, true),
        (TOOLS_TARGET, &tools, false),
    ] {
        let mount = mounts
            .iter()
            .find(|mount| {
                mount_field(&mount_fields(mount), &["target", "destination", "dst"]) == Some(target)
            })
            .with_context(|| format!("no mount at {target}: {mounts:?}"))?;
        let fields = mount_fields(mount);
        ensure!(
            mount_field(&fields, &["type"]) == Some("bind")
                && mount_field(&fields, &["source", "src"]) == source.to_str()
                && is_read_only(&fields) == read_only,
            "{target} must be a bind mount of {} (read-only: {read_only}): {mount}",
            source.display()
        );
    }
    let at_create = mounts_at_create(&directory)?;
    for target in [ACTIONS_TARGET, TOOLS_TARGET] {
        ensure!(
            matches!(at_create.get(target), Some(Some(_))),
            "the source of {target} must exist when the runner is created: {at_create:?}"
        );
    }
    ensure!(
        mode(&tools)? == 0o777,
        "the runner's own tool folder must be mode 0777, as a non-root job may write it: {:o}",
        mode(&tools)?
    );

    let gitlab = DockerRuntime::new(None, Some(SOCKET.to_owned()))
        .with_runner_cache(cache)
        .call(gitlab_start()?)
        .await;
    ensure!(is_succeeded(&gitlab), "gitlab start: {gitlab:?}");
    let created = take_created(&directory);
    ensure!(!created.is_empty(), "the GitLab start created no container");
    for name in forbidden {
        ensure!(
            !created.iter().any(|arg| arg.contains(name)),
            "a GitLab runner got {name}: {created:?}"
        );
    }
    Ok(())
}

/// §2 and #365 req 2 / amendment "Mounting", a runner sharing the Docker socket: its tool cache is
/// `<work folder>/_tool` (`shared_socket_args` sets `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY`
/// to it, unchanged), so the cache's arguments for it carry no second tool cache and no tool-cache
/// variable: the action archives read-only at `/gridops-runner-cache/actions`, then each store
/// unit of the host's arch that has a manifest, sorted, bind-mounted read-only from
/// `tools/store/<tool>/<version>/<arch>.unit` at `<work folder>/_tool/<tool>/<version>`. A unit of
/// another arch is never mounted.
#[tokio::test]
async fn a_runner_sharing_the_socket_gets_each_unit_read_only_in_its_work_folder_and_no_second_tool_cache()
-> Result<()> {
    let scratch = Scratch::new("socket-args")?;
    let cache = offline_cache(&scratch.0, PLENTY);
    harvest_tools(
        &cache,
        &scratch.0,
        &[
            ("node", "20.1.0", ARCH),
            ("go", "1.22.0", ARCH),
            ("node", "18.0.0", OTHER_ARCH),
        ],
        4096,
    )
    .await?;
    let environment = new_environment()?;
    let args = cache.runner_args(environment, true);
    let (variables, mounts) = variables_and_mounts(&args);
    ensure!(
        variables
            == [format!(
                "ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE={ACTIONS_TARGET}"
            )],
        "a socket runner must get only the archive cache variable: {args:?}"
    );
    ensure!(
        !args.iter().any(|arg| arg.contains(TOOLS_TARGET)),
        "a socket runner must get no second tool cache: {args:?}"
    );
    let fields = mount_fields(&mounts[0]);
    ensure!(
        mount_field(&fields, &["target", "destination", "dst"]) == Some(ACTIONS_TARGET)
            && is_read_only(&fields),
        "the archives must be mounted read-only at {ACTIONS_TARGET} first: {}",
        mounts[0]
    );
    let tools = format!(
        "{}/_tool",
        gridops_core::fleet::shared_work_folder(environment)
    );
    let units = mounts_under(&args, &tools);
    let expected = [("go", "1.22.0"), ("node", "20.1.0")];
    ensure!(
        units.len() == expected.len()
            && units
                .iter()
                .zip(expected)
                .all(|(mount, (tool, version))| mount.is_unit_overlay(
                    &store_unit(&scratch.0, tool, version),
                    &format!("{tools}/{tool}/{version}")
                )),
        "a socket runner must get exactly go/1.22.0 and node/20.1.0, in that order, each its {ARCH}.unit through a writable overlay at {tools}/<tool>/<version> (node/18.0.0 is {OTHER_ARCH} only): {args:?}"
    );
    ensure!(
        mounts.len() == 1 + expected.len(),
        "a socket runner must get the archives and the units, and no other mount: {args:?}"
    );
    Ok(())
}

/// AC2: before it creates a runner, Start deletes an archive whose content no longer matches its
/// `.sha256` (one byte changed) and one with no `.sha256`, so neither is in the mount; a good one
/// stays and is mounted.
#[tokio::test]
async fn a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created() -> Result<()> {
    let Some(directory) =
        stand_in("a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let good = noise("good", 64 * 1024);
    let good_archive = write_archive(
        &state,
        ("actions", "checkout", SHA_A),
        &good,
        Some(&sha256_hex(&good)),
    )?;
    let mut damaged = noise("damaged", 64 * 1024);
    let recorded = sha256_hex(&damaged);
    damaged[4096] ^= 0x01;
    let damaged_archive = write_archive(
        &state,
        ("actions", "setup-node", SHA_B),
        &damaged,
        Some(&recorded),
    )?;
    let unrecorded_archive = write_archive(
        &state,
        ("octo-org", "hello-action", SHA_C),
        &noise("unrecorded", 64 * 1024),
        None,
    )?;

    let response = DockerRuntime::new(None, None)
        .with_runner_cache(offline_cache(&state, PLENTY))
        .call(github_start(new_environment()?)?)
        .await;
    ensure!(is_succeeded(&response), "start: {response:?}");
    let at_create = mounts_at_create(&directory)?;
    let mounted = at_create
        .get(ACTIONS_TARGET)
        .cloned()
        .flatten()
        .with_context(|| format!("no action archives were mounted: {at_create:?}"))?;
    ensure!(
        mounted.contains(&format!("actions_checkout/{SHA_A}.tar.gz")),
        "the good archive must be mounted: {mounted:?}"
    );
    for (name, sha, archive) in [
        ("damaged", SHA_B, &damaged_archive),
        ("unrecorded", SHA_C, &unrecorded_archive),
    ] {
        ensure!(
            !mounted
                .iter()
                .any(|path| path.ends_with(&format!("{sha}.tar.gz"))),
            "the {name} archive was mounted for the runner: {mounted:?}"
        );
        ensure!(!archive.exists(), "the {name} archive was not deleted");
    }
    ensure!(
        fs::read(&good_archive)? == good,
        "the good archive must be kept as it was"
    );
    Ok(())
}

/// Runs `git` in `folder` with a fixed identity and no user or system configuration.
fn git(folder: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-02T03:04:05Z")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05Z")
        .output()?;
    ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn git_text(folder: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(folder, args)?)?.trim().to_owned())
}

/// A bare repository `<upstream>/<owner>/<repo>.git` with two commits; answers it and both
/// commits' SHAs, oldest first.
fn upstream_repository(
    scratch: &Path,
    owner: &str,
    repo: &str,
) -> Result<(PathBuf, String, String)> {
    let work = scratch.join("work");
    fs::create_dir_all(work.join("dist"))?;
    git(&work, &["init", "-q", "-b", "main"])?;
    fs::write(
        work.join("action.yml"),
        "name: hello\nruns:\n  using: node20\n  main: dist/index.js\n",
    )?;
    fs::write(work.join("dist/index.js"), "console.log('one');\n")?;
    fs::set_permissions(
        work.join("dist/index.js"),
        fs::Permissions::from_mode(0o755),
    )?;
    git(&work, &["add", "-A"])?;
    git(&work, &["commit", "-q", "-m", "one"])?;
    let first = git_text(&work, &["rev-parse", "HEAD"])?;
    fs::write(work.join("dist/index.js"), "console.log('two');\n")?;
    fs::write(work.join("README.md"), "second commit\n")?;
    git(&work, &["add", "-A"])?;
    git(&work, &["commit", "-q", "-m", "two"])?;
    let second = git_text(&work, &["rev-parse", "HEAD"])?;
    let bare = scratch
        .join("upstream")
        .join(owner)
        .join(format!("{repo}.git"));
    fs::create_dir_all(bare.parent().context("a bare repository has a folder")?)?;
    let bare_text = bare.display().to_string();
    git(
        scratch,
        &[
            "clone",
            "-q",
            "--bare",
            &work.display().to_string(),
            &bare_text,
        ],
    )?;
    git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"])?;
    Ok((bare, first, second))
}

fn gunzip(path: &Path) -> Result<Vec<u8>> {
    let output = Command::new("gzip").arg("-dc").arg(path).output()?;
    ensure!(
        output.status.success(),
        "{} is not a gzip file: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

/// AC3: an archive built from a local `file://` upstream is `git archive` of exactly the commit it
/// names (with GitHub's tarball prefix, not the tip of the branch), its `.sha256` records its
/// SHA-256, and its `.used` is written when it is built. A build that cannot fetch its commit
/// leaves no file behind.
#[tokio::test]
async fn an_archive_is_git_archive_of_exactly_its_commit_and_records_its_sha256() -> Result<()> {
    let scratch = Scratch::new("build")?;
    let (bare, first, second) = upstream_repository(&scratch.0, "octo-org", "hello-action")?;
    ensure!(first != second, "the upstream needs two commits");
    let state = scratch.0.join("state");
    fs::create_dir(&state)?;
    let cache = RunnerCache::new(state.clone(), PLENTY)
        .with_upstream(format!("file://{}", scratch.0.join("upstream").display()));
    let action = |sha: &str| ActionRef {
        owner: "octo-org".to_owned(),
        repo: "hello-action".to_owned(),
        sha: sha.to_owned(),
    };

    ensure!(
        cache.build_archive(&action(SHA_D)).await.is_err(),
        "a commit the upstream does not have must fail the build"
    );
    let left = files_under(&runner_cache_root(&state))?;
    ensure!(
        left.is_empty(),
        "a failed build left files behind: {left:?}"
    );

    cache
        .build_archive(&action(&first))
        .await
        .map_err(|error| anyhow!("building {first}: {error:?}"))?;
    let archive = archive_path(&state, "octo-org", "hello-action", &first);
    let bytes =
        fs::read(&archive).with_context(|| format!("{} was not built", archive.display()))?;
    let expected = git(
        &bare,
        &[
            "archive",
            "--format=tar",
            &format!("--prefix=octo-org-hello-action-{first}/"),
            &first,
        ],
    )?;
    ensure!(
        gunzip(&archive)? == expected,
        "the archive must be `git archive --format=tar.gz --prefix=octo-org-hello-action-{first}/ {first}`"
    );
    let record = fs::read_to_string(with_suffix(&archive, ".sha256"))?;
    ensure!(
        record.split_whitespace().next() == Some(sha256_hex(&bytes).as_str()),
        "the .sha256 must record the archive's SHA-256 ({}): {record:?}",
        sha256_hex(&bytes)
    );
    ensure!(
        with_suffix(&archive, ".used").exists(),
        "an archive's .used must be written when it is built"
    );
    Ok(())
}

/// #365 req 1, a runner that does not share the socket (req 9): with tens of MB of tools in the
/// store, a GitHub Prepare writes under 1 MiB in all under `runner-cache/` outside `tools/store/`:
/// no tool is copied for the runner, however large the store. (A runner that shares the socket
/// cannot be prepared here, as its externals cache sits at a fixed host path; Prepare's part of
/// the runner cache does not depend on the socket.)
#[tokio::test]
async fn prepare_writes_no_tool_copy_however_large_the_store() -> Result<()> {
    let Some(directory) = stand_in("prepare_writes_no_tool_copy_however_large_the_store")? else {
        return Ok(());
    };
    let state = directory.join("state");
    let cache = offline_cache(&state, PLENTY);
    harvest_tools(
        &cache,
        &directory,
        &[
            ("node", "20.1.0", ARCH),
            ("go", "1.22.0", ARCH),
            ("python", "3.12.1", ARCH),
        ],
        12 * MIB,
    )
    .await?;
    let (root, store) = (
        runner_cache_root(&state),
        runner_cache_root(&state).join("tools/store"),
    );
    let stored = bytes_under(&store);
    ensure!(
        stored >= 36 * MIB_BYTES,
        "the harvest that sets up this test stored only {stored} bytes: {:?}",
        paths_under(&store)?
    );
    let before = bytes_under(&root) - stored;

    let runtime = DockerRuntime::new(None, None).with_runner_cache(cache);
    let environment = new_environment()?;
    let prepared = runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let written = (bytes_under(&root) - bytes_under(&store)).saturating_sub(before);
    ensure!(
        written < MIB_BYTES,
        "Prepare wrote {written} bytes under runner-cache/ outside tools/store/ with {stored} bytes of tools in the store: it must copy none of them (runner tool folder: {:?})",
        paths_under(&runner_tools(&state, environment))?
    );
    ensure!(
        bytes_under(&store) == stored,
        "Prepare must leave the store as it was"
    );
    Ok(())
}

/// #365 req 2, req 9 and the amendment's "Mounting" (A findings 4, 5 and 12), a runner that does
/// not share the socket: Start gives it its own tool folder read-write at
/// `/gridops-runner-cache/tools` (first), then each store unit of the host's arch that has a
/// manifest, sorted, as a read-only bind mount of `tools/store/<tool>/<version>/<arch>.unit` at
/// `/gridops-runner-cache/tools/<tool>/<version>`, there at create with `<arch>/` and
/// `<arch>.complete` in it (what `@actions/tool-cache`'s `find` needs). None for a unit without a
/// manifest, none for another arch of a stored version. The variables are unchanged. The marker
/// rule on the host side: at create, the runner's own folder holds only the mount points, empty
/// folders the agent made (mode 0777, as are their `<tool>/` parents), and no `.complete`. These
/// are exactly the arguments `runner_args` answers.
#[tokio::test]
async fn start_mounts_each_verified_unit_of_the_hosts_arch_read_only() -> Result<()> {
    let Some(directory) = stand_in("start_mounts_each_verified_unit_of_the_hosts_arch_read_only")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let cache = offline_cache(&state, PLENTY);
    harvest_tools(
        &cache,
        &directory,
        &[
            ("node", "20.1.0", ARCH),
            ("node", "20.1.0", OTHER_ARCH),
            ("go", "1.22.0", ARCH),
            ("python", "3.12.1", ARCH),
        ],
        4096,
    )
    .await?;
    // Checked once Start has run, after its own assertions: what this test's setup relies on.
    let unmanifested = fs::remove_file(store_manifest(&state, "python", "3.12.1"));

    let runtime = DockerRuntime::new(None, None).with_runner_cache(cache.clone());
    let environment = new_environment()?;
    let prepared = runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let started = runtime.call(github_start(environment)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let created = take_created(&directory);

    let units = mounts_under(&created, TOOLS_TARGET);
    let expected = [("go", "1.22.0"), ("node", "20.1.0")];
    ensure!(
        units.len() == expected.len()
            && units
                .iter()
                .zip(expected)
                .all(|(mount, (tool, version))| mount.is_unit_overlay(
                    &store_unit(&state, tool, version),
                    &format!("{TOOLS_TARGET}/{tool}/{version}")
                )),
        "Start must mount exactly go/1.22.0 and node/20.1.0, in that order, each its {ARCH}.unit through a writable overlay at {TOOLS_TARGET}/<tool>/<version> (python has no manifest; node's {OTHER_ARCH}.unit is another arch): {units:?}\n{created:?}"
    );
    ensure!(
        !created
            .iter()
            .any(|arg| arg.contains("python") || arg.contains(&format!("{OTHER_ARCH}.unit"))),
        "a unit without a manifest, or of another arch, must not reach the runner: {created:?}"
    );
    unmanifested.with_context(|| {
        format!(
            "harvest must write each unit's manifest beside it, at {}: {:?}",
            store_manifest(&state, "python", "3.12.1").display(),
            paths_under(&store_version(&state, "python", "3.12.1"))
        )
    })?;
    let other = store_version(&state, "node", "20.1.0").join(format!("{OTHER_ARCH}.unit"));
    ensure!(
        other.is_dir(),
        "harvest must store a job's {OTHER_ARCH} build as its own unit {}: {:?}",
        other.display(),
        paths_under(&store_version(&state, "node", "20.1.0"))?
    );
    let own = runner_tools(&state, environment);
    let own_at = created
        .windows(2)
        .position(|pair| {
            pair[0] == "--mount" && Mount::parse(&pair[1]).target.as_deref() == Some(TOOLS_TARGET)
        })
        .with_context(|| format!("no mount at {TOOLS_TARGET}: {created:?}"))?;
    let own_mount = Mount::parse(&created[own_at + 1]);
    ensure!(
        own_mount.kind.as_deref() == Some("bind")
            && own_mount.source.as_deref() == own.to_str()
            && !own_mount.read_only,
        "the runner's own tool folder {} must stay a read-write bind mount at {TOOLS_TARGET}: {own_mount:?}",
        own.display()
    );
    let first_unit = created
        .windows(2)
        .position(|pair| {
            pair[0] == "--mount"
                && Mount::parse(&pair[1])
                    .target
                    .is_some_and(|target| target.starts_with(&format!("{TOOLS_TARGET}/")))
        })
        .unwrap_or(usize::MAX);
    ensure!(
        own_at < first_unit,
        "the runner's own tool folder must be mounted before the units inside it: {created:?}"
    );
    let (mut variables, _) = variables_and_mounts(&created);
    variables.retain(|variable| {
        [
            "ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE=",
            "RUNNER_TOOL_CACHE=",
            "AGENT_TOOLSDIRECTORY=",
        ]
        .iter()
        .any(|name| variable.starts_with(name))
    });
    variables.sort();
    ensure!(
        variables
            == [
                format!("ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE={ACTIONS_TARGET}"),
                format!("AGENT_TOOLSDIRECTORY={TOOLS_TARGET}"),
                format!("RUNNER_TOOL_CACHE={TOOLS_TARGET}"),
            ],
        "the runner-cache variables must stay as they were: {variables:?}"
    );

    let at_create = mounts_at_create(&directory)?;
    for (tool, version) in expected {
        let listing = at_create
            .get(&format!("{TOOLS_TARGET}/{tool}/{version}"))
            .cloned()
            .flatten()
            .with_context(|| {
                format!("{tool}/{version}'s unit was missing at create: {at_create:?}")
            })?;
        for wanted in [format!("{ARCH}.complete"), format!("{ARCH}/bin/{tool}")] {
            ensure!(
                listing.contains(&wanted),
                "the runner must see {tool}/{version}/{wanted} through the mount, or @actions/tool-cache misses: {listing:?}"
            );
        }
    }
    let own_listing = at_create
        .get(TOOLS_TARGET)
        .cloned()
        .flatten()
        .with_context(|| {
            format!("the runner's own tool folder was missing at create: {at_create:?}")
        })?;
    ensure!(
        own_listing == ["go", "go/1.22.0", "node", "node/20.1.0"],
        "at create, the runner's own tool folder must hold exactly the agent's empty mount points, and no .complete beside them: {own_listing:?}"
    );
    for level in [
        own.clone(),
        own.join("go"),
        own.join("go/1.22.0"),
        own.join("node"),
        own.join("node/20.1.0"),
    ] {
        ensure!(
            mode(&level)? == 0o777,
            "{} must be mode 0777, made by the agent before create: {:o}",
            level.display(),
            mode(&level)?
        );
    }
    ensure!(
        contains_run(&created, &cache.runner_args(environment, false)),
        "Start's runner-cache arguments must be exactly runner_args: {:?}\n{created:?}",
        cache.runner_args(environment, false)
    );
    Ok(())
}

/// Starts a GitHub runner for `environment` and records what Docker would answer to Cleanup's
/// `inspect` of it.
async fn start_for_cleanup(
    directory: &Path,
    runtime: &DockerRuntime,
    environment: PreparedEnvironmentId,
) -> Result<()> {
    let started = runtime.call(github_start(environment)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let created = take_created(directory);
    inspect_like_docker(directory, &created, environment)
}

/// Writes the runner's worker log into the stand-in container's file system.
fn container_worker_log(directory: &Path, log: &str) -> Result<()> {
    let diag = directory
        .join("container")
        .join(WORKING_DIR.trim_start_matches('/'))
        .join("_diag");
    fs::create_dir_all(&diag)?;
    fs::write(
        diag.join("Runner_20261210-091400-utc.log"),
        "[2026-12-10 09:14:00Z INFO Runner] Listening for Jobs\n",
    )?;
    fs::write(diag.join("Worker_20261210-091402-utc.log"), log)?;
    Ok(())
}

/// AC5, a runner that does not share the socket: Cleanup harvests from the runner's own tool
/// folder after `docker rm`, and stores only the entries with their `.complete` marker, whole even
/// when the job left a file only its own user could read. #365: each is stored as a unit,
/// `<arch>.unit/` holding the files as `<arch>/` and the `<arch>.complete` marker, with its
/// manifest beside it; the manifest verifies, so the hourly pass keeps the unit and the next Start
/// mounts it read-only. A unit already in the store, which the runner had mounted (so Cleanup's
/// `inspect` lists its source, A finding 7), is neither harvested again from its empty mount point
/// nor changed or removed. The runner's folder is gone after Cleanup.
#[tokio::test]
async fn cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed() -> Result<()>
{
    let Some(directory) =
        stand_in("cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    harvest_tools(
        &offline_cache(&state, PLENTY),
        &directory,
        &[("go", "1.22.0", ARCH)],
        4096,
    )
    .await?;
    let go = store_unit(&state, "go", "1.22.0");
    let go_kept = (
        identity(&go).with_context(|| {
            format!(
                "harvest must store go 1.22.0 as the unit {}: {:?}",
                go.display(),
                paths_under(&store_version(&state, "go", "1.22.0"))
            )
        })?,
        mode(&go)?,
        tree(&go)?,
        fs::read(store_manifest(&state, "go", "1.22.0"))?,
    );
    let runtime = DockerRuntime::new(None, None).with_runner_cache(offline_cache(&state, PLENTY));
    let environment = new_environment()?;
    start_for_cleanup(&directory, &runtime, environment).await?;
    // #377: the runner gets go 1.22.0 through an overlay whose upper folder is its own; what the
    // job writes into the cached tool lands there.
    let overlay = runner_cache_root(&state)
        .join("tools/overlays")
        .join(environment.to_string());
    let upper = overlay.join("go/1.22.0/upper");
    ensure!(
        upper.is_dir() && overlay.join("go/1.22.0/work").is_dir(),
        "Start must make the runner's overlay folders for the stored go 1.22.0: {:?}",
        paths_under(&overlay)?
    );
    let written = upper.join(format!("{ARCH}/lib/node_modules/@scope/pkg"));
    fs::create_dir_all(&written)?;
    fs::write(written.join("index.js"), "installed globally by the job\n")?;
    container_worker_log(&directory, &worker_log(&[]))?;
    // What the job's setup actions left in the runner's tool cache.
    let tools = runner_tools(&state, environment);
    let node = write_tool(&tools, "node", "20.1.0", 128 * 1024, true)?;
    write_tool(&tools, "python", "3.12.1", 128 * 1024, false)?;
    // A process of the job still writes until its container is removed.
    let late = format!("node/20.1.0/{ARCH}/lib/written-as-the-job-ended.txt");
    fs::write(directory.join("written-at-exit"), late)?;
    // A file only the job's user could read (as Playwright leaves Chromium's deb.deps): Cleanup
    // makes the folder readable first, so the entry is still stored whole.
    let private = node.join("lib/only-the-job-user-reads.txt");
    fs::write(&private, "the job's own\n")?;
    let mut harvested = tree(&node)?;
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000))?;
    harvested.insert(
        "lib/written-as-the-job-ended.txt".to_owned(),
        Node::File {
            sha256: sha256_hex(b"written as the job ended\n"),
            executable: false,
        },
    );

    let cleaned = runtime.call(cleanup_request(environment)?).await;
    ensure!(is_succeeded(&cleaned), "cleanup: {cleaned:?}");
    ensure!(
        tree(&store_entry(&state, "node", "20.1.0"))? == harvested,
        "the complete entry must be stored as the job left it when its container was removed (harvest runs after docker rm)"
    );
    let unit = store_unit(&state, "node", "20.1.0");
    ensure!(
        fs::symlink_metadata(unit.join(format!("{ARCH}.complete")))
            .is_ok_and(|metadata| metadata.is_file()),
        "a stored unit must hold its {ARCH}.complete marker beside the files: {:?}",
        paths_under(&unit)?
    );
    ensure!(
        store_manifest(&state, "node", "20.1.0").exists(),
        "a stored unit must have its manifest"
    );
    ensure!(
        !runner_cache_root(&state)
            .join("tools/store/python")
            .exists(),
        "an entry with no .complete marker was harvested"
    );
    ensure!(
        !tools.exists(),
        "Cleanup must remove the runner's tool folder"
    );
    ensure!(
        !overlay.exists(),
        "Cleanup must remove the runner's overlay folder, writes into the cached tool and all: {:?}",
        paths_under(&overlay)?
    );
    ensure!(
        !runner_cache_root(&state)
            .join("tools/store/go/1.22.0")
            .join(ARCH)
            .exists()
            && paths_under(&store_version(&state, "go", "1.22.0"))?
                .iter()
                .all(|path| !path.contains("node_modules")),
        "the job's write into the cached go must never reach the store: {:?}",
        paths_under(&store_version(&state, "go", "1.22.0"))?
    );
    ensure!(
        fs::read_to_string(directory.join("calls"))?
            .lines()
            .any(|call| call == format!("rm -f -v {CONTAINER_ID}")),
        "Cleanup must remove the container with -v, so its anonymous overlay volumes go too"
    );
    ensure!(
        (
            identity(&go)?,
            mode(&go)?,
            tree(&go)?,
            fs::read(store_manifest(&state, "go", "1.22.0"))?,
        ) == go_kept
            && paths_under(&store_version(&state, "go", "1.22.0"))?.len() == go_kept.2.len() + 2,
        "Cleanup must harvest from, change and remove nothing of the mounted unit {}: {:?}",
        go.display(),
        paths_under(&store_version(&state, "go", "1.22.0"))?
    );

    docker::check_runner_cache(&offline_cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the pass: {error:?}"))?;
    ensure!(
        tree(&store_entry(&state, "node", "20.1.0"))? == harvested
            && store_manifest(&state, "node", "20.1.0").exists(),
        "the harvested unit's manifest must verify, so the pass keeps it"
    );
    let next = new_environment()?;
    let started = runtime.call(github_start(next)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let created = take_created(&directory);
    ensure!(
        mounts_under(&created, TOOLS_TARGET)
            .iter()
            .any(|mount| mount.is_unit_overlay(&unit, &format!("{TOOLS_TARGET}/node/20.1.0"))),
        "the next runner must get the harvested unit through an overlay: {created:?}"
    );
    Ok(())
}

/// AC5 and AC7 for a runner sharing the Docker socket: its tool cache is `<work folder>/_tool` and
/// its worker log is in `<runner root>/_diag` on the host, both found from the container's mounts
/// (the roots are parameters, so a test can use its own). A runner without the socket is harvested
/// from its own tool folder and its log is read from the container. Harvest from the picked folder
/// stores the entry; reading the picked log refreshes `.used` only for the archives it names.
#[tokio::test]
async fn a_socket_runner_is_harvested_from_its_work_folder_and_its_log_read_from_its_runner_root()
-> Result<()> {
    let scratch = Scratch::new("socket-cleanup")?;
    let (work_root, runners_root, state) = (
        scratch.0.join("work"),
        scratch.0.join("runners"),
        scratch.0.join("state"),
    );
    let root = runner_cache_root(&state);
    let environment = new_environment()?;
    let work = work_root.join(environment.to_string());
    let runner_root = runners_root.join(environment.to_string());
    let text = |path: &Path| path.display().to_string();

    let socket_mounts = [
        SOCKET.to_owned(),
        text(&work),
        text(&runner_root),
        format!("/var/lib/gridops-agent/externals/{}", "ab".repeat(32)),
        text(&root.join("actions")),
    ];
    let socket_mounts: Vec<&str> = socket_mounts.iter().map(String::as_str).collect();
    let sources = runner_cache::cleanup_sources(&socket_mounts, &work_root, &runners_root, &root);
    ensure!(
        sources.tool_cache.as_deref() == Some(work.join("_tool").as_path()),
        "a socket runner's tool cache is its work folder's _tool: {:?}",
        sources.tool_cache
    );
    ensure!(
        sources.work.as_deref() == Some(work.as_path()),
        "a socket runner's work folder is read for the Go versions its job asked for: {:?}",
        sources.work
    );
    let diag = runner_root.join("_diag");
    ensure!(
        matches!(&sources.worker_log, WorkerLog::Host(path) if *path == diag),
        "a socket runner's worker log is in its runner root on the host, {}",
        diag.display()
    );

    let own_tools = runner_tools(&state, environment);
    let plain_mounts = [text(&root.join("actions")), text(&own_tools)];
    let plain_mounts: Vec<&str> = plain_mounts.iter().map(String::as_str).collect();
    let sources = runner_cache::cleanup_sources(&plain_mounts, &work_root, &runners_root, &root);
    ensure!(
        sources.tool_cache.as_deref() == Some(own_tools.as_path()),
        "a runner without the socket is harvested from its own tool folder: {:?}",
        sources.tool_cache
    );
    ensure!(
        sources.work.is_none(),
        "a runner without the socket has no work folder on the host"
    );
    ensure!(
        matches!(sources.worker_log, WorkerLog::Container),
        "a runner without the socket has its worker log read from the container"
    );

    let cache = offline_cache(&state, PLENTY);
    let node = write_tool(&work.join("_tool"), "node", "22.3.0", 64 * 1024, true)?;
    cache
        .harvest(&work.join("_tool"))
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    ensure!(
        tree(&store_entry(&state, "node", "22.3.0"))? == tree(&node)?,
        "a socket runner's <work folder>/_tool entry must be harvested"
    );

    let named = good_archive(&state, ("actions", "checkout", SHA_A), 4096, days(3))?;
    let unnamed = good_archive(&state, ("actions", "setup-node", SHA_B), 4096, days(3))?;
    fs::create_dir_all(&diag)?;
    fs::write(
        diag.join("Worker_20261210-091402-utc.log"),
        worker_log(&[&format!("actions/checkout@{SHA_A}")]),
    )?;
    cache
        .record_worker_logs(&diag)
        .await
        .map_err(|error| anyhow!("reading the worker log: {error:?}"))?;
    ensure!(
        mtime(&with_suffix(&named, ".used"))? > ago(Duration::from_mins(10))?,
        "the archive the worker log names must have its .used refreshed"
    );
    ensure!(
        mtime(&with_suffix(&unnamed, ".used"))? < ago(days(2))?,
        "an archive the worker log does not name must keep its .used"
    );
    Ok(())
}

/// AC9 (untrusted job output): the worker log is written by the job, so the read is bounded. A
/// `_diag` log naming more distinct, valid actions than `MAX_WORKER_LOG_ACTIONS` (each twice, so
/// de-duplication is exercised too) is answered with exactly that many. Count-based: no timing.
///
/// The cache builds the actions it reads in the background, on the runtime's blocking threads.
/// The test's own runtime is dropped before the folder: that waits for those threads, so nothing
/// writes into the folder while it is removed.
#[test]
fn a_worker_log_naming_more_actions_than_the_bound_is_read_only_up_to_the_bound() -> Result<()> {
    let scratch = Scratch::new("worker-log-bound")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(worker_log_bound(&scratch.0))
}

async fn worker_log_bound(folder: &Path) -> Result<()> {
    let state = folder.join("state");
    let diag = folder.join("_diag");
    fs::create_dir_all(&diag)?;
    let bound = runner_cache::MAX_WORKER_LOG_ACTIONS;
    let mut log = String::new();
    for index in 0..bound + 50 {
        let line = worker_log_line(&format!("octo-org/tool@{index:040x}"));
        log.push_str(&line);
        log.push('\n');
        log.push_str(&line);
        log.push('\n');
    }
    fs::write(diag.join("Worker_20261210-091402-utc.log"), log)?;

    let cache = offline_cache(&state, PLENTY);
    let counted = cache
        .record_worker_logs(&diag)
        .await
        .map_err(|error| anyhow!("reading the worker log: {error:?}"))?;
    ensure!(
        counted == bound,
        "{} distinct actions in the log must give exactly the bound ({bound}), got {counted}",
        bound + 50
    );

    // Under the bound, every distinct action is counted once however often it is named.
    let small = folder.join("small");
    fs::create_dir_all(&small)?;
    fs::write(
        small.join("Worker_20261210-091402-utc.log"),
        worker_log(&[
            &format!("actions/checkout@{SHA_A}"),
            &format!("actions/checkout@{SHA_A}"),
            &format!("actions/setup-node@{SHA_B}"),
        ]),
    )?;
    let counted = cache
        .record_worker_logs(&small)
        .await
        .map_err(|error| anyhow!("reading the small worker log: {error:?}"))?;
    ensure!(counted == 2, "two distinct actions, got {counted}");
    Ok(())
}

/// AC6: the parser takes `<owner>/<repo>` and the SHA from each `Check if action archive` line of
/// a pl-runner worker log (with its `[<timestamp> INFO ActionManager]` prefix), including
/// composite actions' nested ones, and ignores a line that names no action, one with a malformed
/// SHA, and every other line, even one that mentions an archive.
#[test]
fn the_worker_log_parser_takes_each_action_the_runner_looked_up() {
    let log = [
        "[2026-12-10 09:14:02Z INFO Worker] Version: 2.330.0".to_owned(),
        worker_log_line(&format!("actions/checkout@{SHA_A}")),
        format!("[2026-12-10 09:14:05Z INFO ActionManager] Found action archive '{ACTIONS_TARGET}/actions_checkout/{SHA_A}.tar.gz' in cache directory '{ACTIONS_TARGET}'"),
        worker_log_line(&format!("actions/setup-node@{SHA_B}")),
        worker_log_line(&format!("Performant-Labs/ci_tools.v2@{SHA_C}")),
        // The same action again (a second step that uses it).
        worker_log_line(&format!("actions/checkout@{SHA_A}")),
        // No action at all.
        worker_log_line("@"),
        worker_log_line(""),
        // Malformed SHAs: short, long, not hex.
        worker_log_line("actions/cache@0123456"),
        worker_log_line(&format!("actions/cache@{SHA_C}8")),
        worker_log_line("actions/cache@zz23456789abcdef0123456789abcdef01234567"),
        format!("[2026-12-10 09:14:06Z INFO JobRunner] Running actions/upload-artifact@{SHA_D}"),
        "[2026-12-10 09:14:40Z INFO JobRunner] Job completed.".to_owned(),
    ]
    .join("\n");
    let found = pairs(&runner_cache::parse_worker_log(&log));
    assert_eq!(
        found,
        [
            format!("Performant-Labs/ci_tools.v2@{SHA_C}"),
            format!("actions/checkout@{SHA_A}"),
            format!("actions/setup-node@{SHA_B}"),
        ]
    );
}

/// AC9, second half: an owner or repository outside GitHub's character set, or `..`, is dropped
/// before any path or URL is built from it.
#[test]
fn worker_log_names_that_fail_validation_are_dropped() {
    let log = [
        format!("../etc@{SHA_A}"),
        format!("actions/..@{SHA_A}"),
        format!("evil owner/repo@{SHA_A}"),
        format!("owner/repo;rm -rf@{SHA_A}"),
        format!("owner/sub/repo@{SHA_A}"),
        format!("/repo@{SHA_A}"),
        format!("owner/@{SHA_A}"),
        format!("good_owner/good-repo.js@{SHA_B}"),
    ]
    .iter()
    .map(|action| worker_log_line(action))
    .collect::<Vec<_>>()
    .join("\n");
    let found = pairs(&runner_cache::parse_worker_log(&log));
    assert_eq!(found, [format!("good_owner/good-repo.js@{SHA_B}")]);
}

/// AC7, a runner that does not share the socket: Cleanup reads the runner's worker log out of the
/// container before `docker rm` and refreshes `.used` of each cached archive a `Check if action
/// archive` line names, and of no other.
#[tokio::test]
async fn cleanup_refreshes_last_use_only_for_archives_the_worker_log_names() -> Result<()> {
    let Some(directory) =
        stand_in("cleanup_refreshes_last_use_only_for_archives_the_worker_log_names")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let named = good_archive(&state, ("actions", "checkout", SHA_A), 4096, days(3))?;
    let unnamed = good_archive(&state, ("actions", "setup-node", SHA_B), 4096, days(3))?;
    let runtime = DockerRuntime::new(None, None).with_runner_cache(offline_cache(&state, PLENTY));
    let environment = new_environment()?;
    start_for_cleanup(&directory, &runtime, environment).await?;
    container_worker_log(
        &directory,
        &worker_log(&[
            &format!("actions/checkout@{SHA_A}"),
            &format!("octo-org/not-cached@{SHA_C}"),
        ]),
    )?;

    let cleaned = runtime.call(cleanup_request(environment)?).await;
    ensure!(is_succeeded(&cleaned), "cleanup: {cleaned:?}");
    ensure!(
        mtime(&with_suffix(&named, ".used"))? > ago(Duration::from_mins(10))?,
        "the archive the worker log names must have its .used refreshed"
    );
    ensure!(
        mtime(&with_suffix(&unnamed, ".used"))? < ago(days(2))?,
        "an archive the worker log does not name must keep its .used"
    );
    Ok(())
}

/// §3 and AC7: the hourly pass re-hashes everything and evicts an archive whose content no longer
/// matches its `.sha256`, one with no `.sha256`, one not used for 14 days (by its `.used`, not its
/// age), a tool entry with a changed file, and a tool entry harvested more than 30 days ago (by its
/// manifest's mtime). It keeps the rest.
#[tokio::test]
async fn the_pass_evicts_damaged_unrecorded_unused_and_expired_entries() -> Result<()> {
    let Some(directory) =
        stand_in("the_pass_evicts_damaged_unrecorded_unused_and_expired_entries")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let cache = offline_cache(&state, PLENTY);
    let unused = good_archive(&state, ("actions", "checkout", SHA_A), 4096, days(15))?;
    let recent = good_archive(&state, ("actions", "setup-node", SHA_B), 4096, days(13))?;
    set_mtime(&recent, ago(days(40))?)?;
    let mut damaged_bytes = noise("damaged", 4096);
    let recorded = sha256_hex(&damaged_bytes);
    damaged_bytes[7] ^= 0x01;
    let damaged = write_archive(
        &state,
        ("octo-org", "one", SHA_C),
        &damaged_bytes,
        Some(&recorded),
    )?;
    let unrecorded = write_archive(
        &state,
        ("octo-org", "two", SHA_D),
        &noise("unrecorded", 4096),
        None,
    )?;

    let job = directory.join("job-tools");
    write_tool(&job, "go", "1.21.0", 4096, true)?;
    write_tool(&job, "node", "18.0.0", 4096, true)?;
    write_tool(&job, "python", "3.11.0", 4096, true)?;
    cache
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    set_mtime(&store_manifest(&state, "go", "1.21.0"), ago(days(31))?)?;
    set_mtime(&store_manifest(&state, "node", "18.0.0"), ago(days(29))?)?;
    let changed = store_entry(&state, "python", "3.11.0").join("lib/python.txt");
    fs::write(&changed, "changed after harvest\n")?;

    docker::check_runner_cache(&cache)
        .await
        .map_err(|error| anyhow!("the pass: {error:?}"))?;
    for (what, path) in [
        ("an archive not used for 15 days", &unused),
        ("a damaged archive", &damaged),
        ("an archive with no .sha256", &unrecorded),
    ] {
        ensure!(!path.exists(), "{what} must be evicted");
    }
    ensure!(
        recent.exists(),
        "an archive used 13 days ago must be kept, however old the archive itself is"
    );
    ensure!(
        !store_entry(&state, "go", "1.21.0").exists(),
        "a tool harvested 31 days ago must be evicted"
    );
    ensure!(
        !store_entry(&state, "python", "3.11.0").exists(),
        "a tool entry with a changed file must be evicted"
    );
    ensure!(
        store_entry(&state, "node", "18.0.0").exists(),
        "a tool harvested 29 days ago must be kept"
    );
    Ok(())
}

/// AC8 and AC10's "per-runner folders do not count": over `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` the
/// pass evicts action archives least recently used first (by `.used`), then tool entries oldest
/// harvest first, until under 90% of the cap. It measures only `actions/` and `tools/store/`: a
/// runner's own tool folder and the Git and package caches beside it neither count nor are ever
/// touched.
#[tokio::test]
async fn over_the_cap_the_pass_evicts_least_recently_used_archives_then_oldest_tools() -> Result<()>
{
    let Some(directory) =
        stand_in("over_the_cap_the_pass_evicts_least_recently_used_archives_then_oldest_tools")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    // Made in an order, and with archive mtimes, that disagree with when each was last used.
    let c = good_archive(&state, ("octo-org", "c", SHA_C), MIB, days(1))?;
    let a = good_archive(&state, ("octo-org", "a", SHA_A), MIB, days(10))?;
    let b = good_archive(&state, ("octo-org", "b", SHA_B), MIB, days(5))?;
    set_mtime(&c, ago(days(12))?)?;
    set_mtime(&b, ago(days(6))?)?;
    let job = directory.join("job-tools");
    write_tool(&job, "zig", "0.13.0", MIB, true)?;
    write_tool(&job, "deno", "2.0.0", MIB, true)?;
    offline_cache(&state, PLENTY)
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    set_mtime(&store_manifest(&state, "zig", "0.13.0"), ago(days(2))?)?;
    set_mtime(&store_manifest(&state, "deno", "2.0.0"), ago(days(20))?)?;
    // Beside the measured folders: none of it counts, none of it is touched.
    let busy = new_environment()?;
    let busy_tools = runner_tools(&state, busy);
    fs::create_dir_all(&busy_tools)?;
    fs::write(busy_tools.join("big"), noise("busy", 3 * MIB))?;
    fs::write(directory.join("ps-output"), format!("running {busy}\n"))?;
    let outside = [
        state.join("git-cache/mirror.pack"),
        state.join("package-cache/npm/_cacache.bin"),
    ];
    for path in &outside {
        fs::create_dir_all(path.parent().context("a file has a folder")?)?;
        fs::write(path, noise("outside", 3 * MIB))?;
    }

    // About 5 MiB measured against 4.8 MiB: evicting the least recently used archive is enough.
    docker::check_runner_cache(&offline_cache(&state, 48 * MIB_BYTES / 10))
        .await
        .map_err(|error| anyhow!("the first pass: {error:?}"))?;
    ensure!(
        !a.exists(),
        "the least recently used archive must be evicted first"
    );
    ensure!(
        b.exists() && c.exists(),
        "only the least recently used archive was needed to get under 90% of the cap"
    );
    ensure!(
        store_entry(&state, "deno", "2.0.0").exists()
            && store_entry(&state, "zig", "0.13.0").exists(),
        "no tool may be evicted while an archive is enough"
    );

    // About 4 MiB against 1.8 MiB: every archive goes, then the oldest-harvested tool.
    docker::check_runner_cache(&offline_cache(&state, 18 * MIB_BYTES / 10))
        .await
        .map_err(|error| anyhow!("the second pass: {error:?}"))?;
    ensure!(
        !b.exists() && !c.exists(),
        "every archive goes before any tool"
    );
    ensure!(
        !store_entry(&state, "deno", "2.0.0").exists(),
        "the oldest-harvested tool must be evicted next"
    );
    ensure!(
        store_entry(&state, "zig", "0.13.0").exists(),
        "the newest tool was not needed to get under 90% of the cap"
    );

    ensure!(
        busy_tools.join("big").exists(),
        "a runner's own tool folder is never evicted"
    );
    for path in &outside {
        ensure!(
            path.exists(),
            "the pass touched {}, outside runner-cache/",
            path.display()
        );
    }
    Ok(())
}

/// AC9, first half: harvest refuses a whole entry that holds an absolute link, a link that leads
/// outside the entry, or anything that is not a file, folder or link (a FIFO), and never follows a
/// link: a good entry's links, even one to its own folder, are stored as links.
#[tokio::test]
async fn harvest_refuses_entries_with_escaping_links_or_special_files() -> Result<()> {
    let scratch = Scratch::new("harvest-refusals")?;
    let state = scratch.0.join("state");
    fs::create_dir(&state)?;
    let job = scratch.0.join("job-tools");
    let outside = scratch.0.join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("secret"), "not the job's\n")?;

    let good = write_tool(&job, "good", "1.0.0", 4096, true)?;
    symlink(".", good.join("lib/here"))?;
    let absolute = write_tool(&job, "absolute", "1.0.0", 4096, true)?;
    symlink(outside.join("secret"), absolute.join("lib/secret"))?;
    let escaping = write_tool(&job, "escaping", "1.0.0", 4096, true)?;
    symlink("../../../../../outside", escaping.join("lib/outside"))?;
    let special = write_tool(&job, "special", "1.0.0", 4096, true)?;
    let fifo = Command::new("mkfifo")
        .arg(special.join("lib/pipe"))
        .status()?;
    ensure!(fifo.success(), "mkfifo failed");

    let _ = offline_cache(&state, PLENTY).harvest(&job).await;
    ensure!(
        tree(&store_entry(&state, "good", "1.0.0"))? == tree(&good)?,
        "the good entry must be stored with its links as links"
    );
    let store = runner_cache_root(&state).join("tools/store");
    for refused in ["absolute", "escaping", "special"] {
        ensure!(
            files_under(&store.join(refused))?.is_empty(),
            "the {refused} entry must be refused whole: {:?}",
            files_under(&store.join(refused))?
        );
    }
    ensure!(
        fs::read_to_string(outside.join("secret"))? == "not the job's\n",
        "harvest must leave what a link leads to alone"
    );
    Ok(())
}

/// #377: an evicted unit that only an overlay volume of the agent still has as its lower folder
/// (no container lists it among its mount sources: Docker shows a volume by name) stays whole
/// until that volume is gone, and then the next pass deletes it. Each pass first prunes the
/// agent's overlay volumes that no container uses.
#[tokio::test]
async fn an_evicted_unit_stays_while_an_overlay_volume_holds_it() -> Result<()> {
    let Some(directory) = stand_in("an_evicted_unit_stays_while_an_overlay_volume_holds_it")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    harvest_tools(
        &offline_cache(&state, PLENTY),
        &directory,
        &[("node", "20.1.0", ARCH)],
        64 * 1024,
    )
    .await?;
    let unit = store_unit(&state, "node", "20.1.0");
    let (unit_identity, nodes) = (identity(&unit)?, tree(&unit)?);
    set_mtime(&store_manifest(&state, "node", "20.1.0"), ago(days(31))?)?;
    for folder in [unit.join(ARCH), unit.clone()] {
        set_mtime(&folder, ago(Duration::from_hours(3))?)?;
    }
    let environment = new_environment()?;
    let overlay = runner_overlays(&state, environment).join("node/20.1.0");
    fs::write(directory.join("volumes"), "0a1b2c3d\n")?;
    fs::write(
        directory.join("volume-options"),
        format!(
            "lowerdir={},upperdir={},workdir={}\n",
            unit.display(),
            overlay.join("upper").display(),
            overlay.join("work").display()
        ),
    )?;

    docker::check_runner_cache(&offline_cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the first pass: {error:?}"))?;
    ensure!(
        fs::read_to_string(directory.join("pruned"))
            .unwrap_or_default()
            .lines()
            .any(|line| line == format!("prune -f --filter label={LABEL}")),
        "the pass must prune the agent's overlay volumes that no container uses"
    );
    ensure!(
        fs::symlink_metadata(store_manifest(&state, "node", "20.1.0")).is_err(),
        "the unit expired and must be evicted: {:?}",
        paths_under(&store_version(&state, "node", "20.1.0"))?
    );
    let folder = folder_with_identity(&runner_cache_root(&state), unit_identity).with_context(
        || {
            format!(
                "the evicted unit is an overlay's lower folder: it must stay until that volume is gone; left: {:?}",
                files_under(&runner_cache_root(&state)).unwrap_or_default()
            )
        },
    )?;
    ensure!(
        tree(&folder)? == nodes,
        "the evicted unit must stay whole while an overlay volume holds it"
    );

    fs::remove_file(directory.join("volumes"))?;
    fs::remove_file(directory.join("volume-options"))?;
    docker::check_runner_cache(&offline_cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the second pass: {error:?}"))?;
    ensure!(
        folder_with_identity(&runner_cache_root(&state), unit_identity).is_none(),
        "once no volume holds it, the next pass must delete the evicted unit: {:?}",
        files_under(&runner_cache_root(&state))?
    );
    Ok(())
}

/// AC10: the pass removes a runner's tool folder that is older than one hour (by its mtime) and
/// whose environment has no container of the agent; it keeps one whose container is stopped but
/// not yet cleaned up (`docker ps -a`), and one made in the last hour. The same holds for each
/// runner's overlay folder (#377).
#[tokio::test]
async fn the_pass_removes_only_stale_tool_folders_with_no_container() -> Result<()> {
    let Some(directory) = stand_in("the_pass_removes_only_stale_tool_folders_with_no_container")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let (orphan, stopped, fresh) = (new_environment()?, new_environment()?, new_environment()?);
    for (environment, age) in [
        (orphan, Duration::from_hours(2)),
        (stopped, Duration::from_hours(2)),
        (fresh, Duration::from_mins(10)),
    ] {
        let folder = runner_tools(&state, environment);
        write_tool(&folder, "node", "20.1.0", 4096, true)?;
        fs::write(folder.join(format!("left-by-{environment}")), "")?;
        set_mtime(&folder, ago(age)?)?;
        // #377: the runner's overlay folder, with a job's write into a cached tool.
        let overlay = runner_overlays(&state, environment).join("node/20.1.0");
        fs::create_dir_all(overlay.join("upper/lib"))?;
        fs::create_dir_all(overlay.join("work"))?;
        fs::write(
            overlay.join(format!("upper/lib/overlay-of-{environment}")),
            "",
        )?;
        set_mtime(&runner_overlays(&state, environment), ago(age)?)?;
    }
    fs::write(directory.join("ps-output"), format!("exited {stopped}\n"))?;

    docker::check_runner_cache(&offline_cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the pass: {error:?}"))?;
    let left = files_under(&runner_cache_root(&state))?;
    ensure!(
        !left
            .iter()
            .any(|path| path.ends_with(&format!("left-by-{orphan}"))),
        "a tool folder older than an hour with no container must be removed (not moved): {left:?}"
    );
    ensure!(
        runner_tools(&state, stopped)
            .join(format!("left-by-{stopped}"))
            .exists(),
        "a stopped container still owns its tool folder until Cleanup"
    );
    ensure!(
        runner_tools(&state, fresh)
            .join(format!("left-by-{fresh}"))
            .exists(),
        "a tool folder made in the last hour must be kept"
    );
    ensure!(
        !left
            .iter()
            .any(|path| path.ends_with(&format!("overlay-of-{orphan}"))),
        "an overlay folder older than an hour with no container must be removed, like its tool folder (#377): {left:?}"
    );
    for (environment, why) in [
        (stopped, "a stopped container still owns"),
        (fresh, "a folder made in the last hour keeps"),
    ] {
        ensure!(
            runner_overlays(&state, environment)
                .join(format!("node/20.1.0/upper/lib/overlay-of-{environment}"))
                .exists(),
            "{why} its overlay folder (#377)"
        );
    }
    Ok(())
}

/// AC10: a Start that fails removes the runner's tool folder, mount points and all (#365: Start
/// makes it), and its overlay folder (#377), as no container holds them and no Cleanup would ever
/// find them. The store unit it would
/// have mounted is left as it was.
#[tokio::test]
async fn a_failed_start_removes_the_runner_tool_folder() -> Result<()> {
    let Some(directory) = stand_in("a_failed_start_removes_the_runner_tool_folder")? else {
        return Ok(());
    };
    let state = directory.join("state");
    let cache = offline_cache(&state, PLENTY);
    harvest_tools(&cache, &directory, &[("node", "20.1.0", ARCH)], 4096).await?;
    let entry = store_entry(&state, "node", "20.1.0");
    let kept = tree(&entry)?;
    let runtime = DockerRuntime::new(None, None).with_runner_cache(cache);
    let environment = new_environment()?;
    let prepared = runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let tools = runner_tools(&state, environment);

    fs::write(directory.join("fail-create"), "")?;
    let started = runtime.call(github_start(environment)?).await;
    ensure!(!is_succeeded(&started), "the start must fail: {started:?}");
    ensure!(
        !tools.exists(),
        "a failed Start must remove the runner's tool folder"
    );
    let overlays = runner_overlays(&state, environment);
    ensure!(
        !overlays.exists(),
        "a failed Start must remove the runner's overlay folder (#377): {:?}",
        paths_under(&overlays)?
    );
    ensure!(
        tree(&entry)? == kept,
        "a failed Start must leave the store as it was"
    );
    Ok(())
}

/// #365 req 5 and the amendment's "Harvest", a runner sharing the socket: Cleanup's harvest runs on
/// the host, where the mounts do not exist, and sees `<work folder>/_tool` as the jobs left it: the
/// agent's empty mount points, a container job's own download of a stored version into its empty
/// mount point (marker included), and a version the store lacks. It takes only the new version,
/// stored as a unit (`<arch>/` and `<arch>.complete`) with its manifest; it never takes an empty
/// mount point, never takes a version whose unit the store has, and leaves that unit exactly as it
/// was (same folder, same files, same manifest).
#[tokio::test]
async fn harvest_skips_mount_points_and_stored_units_and_takes_a_new_version() -> Result<()> {
    let scratch = Scratch::new("harvest-mount-points")?;
    let state = scratch.0.join("state");
    let cache = offline_cache(&state, PLENTY);
    harvest_tools(
        &cache,
        &scratch.0,
        &[("node", "20.1.0", ARCH), ("go", "1.22.0", ARCH)],
        4096,
    )
    .await?;
    let unit = store_unit(&state, "node", "20.1.0");
    let unit_identity = identity(&unit).with_context(|| {
        format!(
            "harvest must store node 20.1.0 as the unit {}: {:?}",
            unit.display(),
            paths_under(&store_version(&state, "node", "20.1.0"))
        )
    })?;
    let (unit_tree, manifest) = (
        tree(&unit)?,
        fs::read(store_manifest(&state, "node", "20.1.0"))?,
    );
    let go_before = paths_under(&store_version(&state, "go", "1.22.0"))?;

    let tools = scratch
        .0
        .join("work")
        .join(new_environment()?.to_string())
        .join("_tool");
    for point in ["go/1.22.0", "node/20.1.0"] {
        fs::create_dir_all(tools.join(point))?;
    }
    write_tool(&tools, "node", "20.1.0", 8192, true)?;
    let added = write_tool(&tools, "node", "22.3.0", 4096, true)?;

    let stored = cache
        .harvest(&tools)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    let new_unit = store_unit(&state, "node", "22.3.0");
    ensure!(
        tree(&store_entry(&state, "node", "22.3.0")).ok() == Some(tree(&added)?)
            && fs::symlink_metadata(new_unit.join(format!("{ARCH}.complete")))
                .is_ok_and(|metadata| metadata.is_file())
            && store_manifest(&state, "node", "22.3.0").is_file(),
        "the version the job added must be stored as the unit {}, its files as {ARCH}/ beside {ARCH}.complete, with its manifest: {:?}",
        new_unit.display(),
        paths_under(&store_version(&state, "node", "22.3.0"))?
    );
    ensure!(
        stored == 1,
        "harvest must store the new version only, not the empty mount point or the stored version's download: {stored} stored"
    );
    ensure!(
        identity(&unit)? == unit_identity
            && tree(&unit)? == unit_tree
            && fs::read(store_manifest(&state, "node", "20.1.0"))? == manifest,
        "harvest must leave the stored unit of node 20.1.0 exactly as it was"
    );
    ensure!(
        paths_under(&store_version(&state, "node", "20.1.0"))?
            == [format!("{ARCH}.unit"), format!("{ARCH}.unit.sha256"),]
                .into_iter()
                .chain(unit_tree.keys().map(|path| format!("{ARCH}.unit/{path}")))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
        "a container job's download of a stored version must not be harvested beside its unit: {:?}",
        paths_under(&store_version(&state, "node", "20.1.0"))?
    );
    ensure!(
        paths_under(&store_version(&state, "go", "1.22.0"))? == go_before,
        "an empty mount point must never be harvested"
    );
    Ok(())
}

/// #365 req 7 and the amendment's invariant: the hourly pass evicts two expired units that a
/// container of the agent mounts (one running, one exited: a container in any state still holds
/// its mounts), matching each by the source the container mounts,
/// `tools/store/<tool>/<version>/<arch>.unit`. The folder that mount refers to (the same folder by
/// identity, wherever it now is under `runner-cache/`) stays whole, `<arch>/` and `<arch>.complete`
/// included; the store no longer offers it (no manifest, and a new runner does not get it). The
/// units' folders are three hours old, so parking them in `staging/` or `removing/` would lose
/// them. Once no container mounts them, the next pass deletes them.
#[tokio::test]
async fn an_evicted_unit_stays_readable_until_no_container_mounts_it() -> Result<()> {
    let Some(directory) = stand_in("an_evicted_unit_stays_readable_until_no_container_mounts_it")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let tools = [("node", "20.1.0"), ("go", "1.22.0")];
    harvest_tools(
        &offline_cache(&state, PLENTY),
        &directory,
        &[("node", "20.1.0", ARCH), ("go", "1.22.0", ARCH)],
        64 * 1024,
    )
    .await?;
    let mut kept = BTreeMap::new();
    for (tool, version) in tools {
        let unit = store_unit(&state, tool, version);
        let unit_identity = identity(&unit).with_context(|| {
            format!(
                "harvest must store {tool} {version} as the unit {}: {:?}",
                unit.display(),
                paths_under(&store_version(&state, tool, version))
            )
        })?;
        kept.insert(tool, (unit_identity, tree(&unit)?));
        set_mtime(&store_manifest(&state, tool, version), ago(days(31))?)?;
        for folder in [unit.join(ARCH), unit.clone()] {
            set_mtime(&folder, ago(Duration::from_hours(3))?)?;
        }
    }
    let (running, exited) = (new_environment()?, new_environment()?);
    fs::create_dir(directory.join("mounts"))?;
    for (environment, (tool, version)) in [(running, tools[0]), (exited, tools[1])] {
        fs::write(
            directory.join("mounts").join(environment.to_string()),
            format!(
                "{}\n{}\n{}\n",
                runner_cache_root(&state).join("actions").display(),
                runner_tools(&state, environment).display(),
                store_unit(&state, tool, version).display()
            ),
        )?;
    }
    fs::write(
        directory.join("ps-output"),
        format!("running {running}\nexited {exited}\n"),
    )?;

    docker::check_runner_cache(&offline_cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the first pass: {error:?}"))?;
    for (tool, version) in tools {
        let (unit_identity, nodes) = &kept[tool];
        ensure!(
            fs::symlink_metadata(store_manifest(&state, tool, version)).is_err(),
            "{tool} {version} expired and must be evicted: its manifest must go: {:?}",
            paths_under(&store_version(&state, tool, version))?
        );
        let folder = folder_with_identity(&runner_cache_root(&state), *unit_identity)
            .with_context(|| {
                format!(
                    "{tool} {version} was evicted while a container mounts its unit: that folder must stay (moved aside whole, never deleted or copied) until no container does; left: {:?}",
                    files_under(&runner_cache_root(&state)).unwrap_or_default()
                )
            })?;
        ensure!(
            tree(&folder)? == *nodes,
            "{tool} {version}'s unit, {ARCH}/ and {ARCH}.complete included, must stay whole and readable at {} while a container mounts it",
            folder.display()
        );
    }
    let runtime = DockerRuntime::new(None, None).with_runner_cache(offline_cache(&state, PLENTY));
    let started = runtime.call(github_start(new_environment()?)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let created = take_created(&directory);
    ensure!(
        mounts_under(&created, TOOLS_TARGET).is_empty(),
        "an evicted unit must not be mounted into a new runner: {created:?}"
    );

    fs::remove_file(directory.join("ps-output"))?;
    docker::check_runner_cache(&offline_cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the second pass: {error:?}"))?;
    let left = tree(&runner_cache_root(&state))?;
    for (tool, version) in tools {
        let executable = kept[tool]
            .1
            .get(&format!("{ARCH}/bin/{tool}"))
            .context("write_tool writes bin/<tool>")?;
        ensure!(
            !left.values().any(|node| node == executable),
            "once no container mounts {tool} {version}'s unit, the next pass must delete it: {:?}",
            left.keys().collect::<Vec<_>>()
        );
    }
    Ok(())
}

/// #365 amendment "Transition" (A findings 10 and 13): a store in the layout before #365, as busy
/// hosts have it on disk (`<tool>/<version>/<arch>/` with `<arch>.sha256`), becomes units at the
/// hourly pass by rename, with no byte copied: `<arch>/` moves into `<arch>.unit/` as the same
/// folder (same inode, same files), the `<arch>.complete` marker is written beside it, and the
/// manifest moves beside the unit. The converted unit keeps its manifest through a full pass and a
/// second one, and the next Start mounts it read-only. An old entry that does not match its
/// manifest is evicted and never mounted.
#[tokio::test]
async fn the_pass_converts_the_old_store_into_units_without_copying() -> Result<()> {
    let Some(directory) = stand_in("the_pass_converts_the_old_store_into_units_without_copying")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let store = runner_cache_root(&state).join("tools/store");
    write_tool(&store, "node", "20.1.0", MIB, false)?;
    let old = old_store_entry(&state, "node", "20.1.0");
    write_old_manifest(&old, &old_store_manifest(&state, "node", "20.1.0"))?;
    let (old_identity, file_identity, nodes) = (
        identity(&old)?,
        identity(&old.join("bin/node"))?,
        tree(&old)?,
    );
    write_tool(&store, "go", "1.22.0", 4096, false)?;
    let damaged = old_store_entry(&state, "go", "1.22.0");
    write_old_manifest(&damaged, &old_store_manifest(&state, "go", "1.22.0"))?;
    fs::write(damaged.join("lib/go.txt"), "changed after harvest\n")?;

    for pass in ["first", "second"] {
        docker::check_runner_cache(&offline_cache(&state, PLENTY))
            .await
            .map_err(|error| anyhow!("the {pass} pass: {error:?}"))?;
    }
    let files = store_entry(&state, "node", "20.1.0");
    ensure!(
        identity(&files).ok() == Some(old_identity)
            && identity(&files.join("bin/node")).ok() == Some(file_identity)
            && tree(&files)? == nodes,
        "the pass must rename the old entry {} into the unit as {} (the same folder, nothing copied): {:?}",
        old.display(),
        files.display(),
        paths_under(&store_version(&state, "node", "20.1.0"))?
    );
    let unit = store_unit(&state, "node", "20.1.0");
    ensure!(
        fs::symlink_metadata(unit.join(format!("{ARCH}.complete")))
            .is_ok_and(|metadata| metadata.is_file()),
        "the converted unit must hold its {ARCH}.complete marker: {:?}",
        paths_under(&unit)?
    );
    ensure!(
        store_manifest(&state, "node", "20.1.0").is_file(),
        "the converted unit must keep its manifest, beside it, through two full passes: {:?}",
        paths_under(&store_version(&state, "node", "20.1.0"))?
    );
    ensure!(
        fs::symlink_metadata(&old).is_err()
            && fs::symlink_metadata(old_store_manifest(&state, "node", "20.1.0")).is_err(),
        "nothing of the old layout may stay beside the unit: {:?}",
        paths_under(&store_version(&state, "node", "20.1.0"))?
    );
    ensure!(
        files_under(&store_version(&state, "go", "1.22.0"))?.is_empty(),
        "an old entry that does not match its manifest must be evicted: {:?}",
        paths_under(&store_version(&state, "go", "1.22.0"))?
    );

    let runtime = DockerRuntime::new(None, None).with_runner_cache(offline_cache(&state, PLENTY));
    let started = runtime.call(github_start(new_environment()?)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let created = take_created(&directory);
    let units = mounts_under(&created, TOOLS_TARGET);
    ensure!(
        units.len() == 1 && units[0].is_unit_overlay(&unit, &format!("{TOOLS_TARGET}/node/20.1.0")),
        "the next runner must get exactly the converted unit, through an overlay: {units:?}"
    );
    Ok(())
}
