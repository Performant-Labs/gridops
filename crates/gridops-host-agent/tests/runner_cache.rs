//! The verified runner cache (#299): action archives a GitHub runner reads from
//! `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`, a tool store copied into each runner's own
//! `RUNNER_TOOL_CACHE`, and the hourly verify-and-prune pass, all under `<state dir>/runner-cache`.
//!
//! The Docker side is driven against a stand-in `docker` CLI (its own, so this file merges cleanly
//! with the other Docker tests). The stand-in records every call, the last `docker create`'s
//! arguments and, for each `--mount`, what its source held at that moment. It plays one runner
//! container: `inspect` answers from files the test writes, `cp` copies out of a fake container file
//! system (and fails once the container is removed, as Docker does), `rm` records what the
//! container's mount sources held at that moment, `ps` lists containers from a file (all states only
//! with `-a`), and `run` plays the throwaway containers that empty a folder inside the test's state
//! directory or make it readable (running the agent's own script on it).
//!
//! Every cache here builds archives from a `file://` upstream that does not exist, so nothing ever
//! reaches the network.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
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
/// (`<status> <environment>` per container), `state-dir` (the only tree `run` may empty),
/// `marker` (what `logs` prints) and `unsupported`.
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
        echo "MOUNT $dst" >> "$d/mounts-at-create"
        if [ -d "$src" ]; then listing "$src" >> "$d/mounts-at-create"; else echo '  !missing' >> "$d/mounts-at-create"; fi
      fi
      prev=$a
    done
    rm -f "$d/removed"
    echo fake-container-id ;;
  start) cat > /dev/null ;;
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
    let directory =
        std::env::temp_dir().join(format!("gridops-runner-cache-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&directory)?;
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
    fs::remove_dir_all(&directory)?;
    ensure!(
        output.status.success(),
        "{test} failed with the stand-in Docker\n--- stdout\n{}\n--- stderr\n{}\n--- docker calls\n{calls}\n--- docker calls the stand-in could not answer\n{unsupported}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(None)
}

/// A temporary folder for a test that needs no Docker, removed when it is dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "gridops-runner-cache-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        make_writable(&self.0);
        let _ = fs::remove_dir_all(&self.0);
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

/// Writes a finished `@actions/tool-cache` entry `<tool>/<version>/x64` under `tool_cache`: an
/// executable of `len` bytes, a data file, a relative link to the executable, and the
/// `x64.complete` marker when `complete`.
fn write_tool(
    tool_cache: &Path,
    tool: &str,
    version: &str,
    len: usize,
    complete: bool,
) -> Result<PathBuf> {
    let entry = tool_cache.join(tool).join(version).join("x64");
    fs::create_dir_all(entry.join("bin"))?;
    fs::create_dir_all(entry.join("lib"))?;
    let executable = entry.join("bin").join(tool);
    fs::write(&executable, noise(&format!("{tool}-{version}"), len))?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    fs::write(
        entry.join("lib").join(format!("{tool}.txt")),
        format!("{tool} {version}\n"),
    )?;
    symlink(tool, entry.join("bin").join(format!("{tool}-alias")))?;
    if complete {
        fs::write(tool_cache.join(tool).join(version).join("x64.complete"), "")?;
    }
    Ok(entry)
}

fn store_entry(state: &Path, tool: &str, version: &str) -> PathBuf {
    runner_cache_root(state)
        .join("tools/store")
        .join(tool)
        .join(version)
        .join("x64")
}

fn store_manifest(state: &Path, tool: &str, version: &str) -> PathBuf {
    runner_cache_root(state)
        .join("tools/store")
        .join(tool)
        .join(version)
        .join("x64.sha256")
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

/// §2: a runner sharing the Docker socket already keeps its tool cache in `<work folder>/_tool`, so
/// the cache's arguments for it carry the action archives only, and no second pair of tool-cache
/// variables.
#[test]
fn a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache() -> Result<()> {
    let scratch = Scratch::new("socket-args")?;
    let cache = offline_cache(&scratch.0, PLENTY);
    let args = cache.runner_args(new_environment()?, true);
    let (variables, mounts) = variables_and_mounts(&args);
    ensure!(
        variables
            == [format!(
                "ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE={ACTIONS_TARGET}"
            )],
        "a socket runner must get only the archive cache variable: {args:?}"
    );
    ensure!(
        mounts.len() == 1 && !args.iter().any(|arg| arg.contains(TOOLS_TARGET)),
        "a socket runner must get only the archive cache mount: {args:?}"
    );
    let fields = mount_fields(&mounts[0]);
    ensure!(
        mount_field(&fields, &["target", "destination", "dst"]) == Some(ACTIONS_TARGET)
            && is_read_only(&fields),
        "the archives must be mounted read-only at {ACTIONS_TARGET}: {}",
        mounts[0]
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

/// AC4: Prepare copies each tool-store entry into the runner's own tool folder while hashing it.
/// An entry with one changed file is evicted from the store and not copied; a good one is copied
/// as it was (links kept as links), with its `x64.complete` marker, and the folder levels a job
/// writes are mode 0777. Start then mounts exactly that folder.
#[tokio::test]
async fn prepare_copies_only_tool_entries_that_match_their_manifest() -> Result<()> {
    let Some(directory) = stand_in("prepare_copies_only_tool_entries_that_match_their_manifest")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let cache = offline_cache(&state, PLENTY);
    let job = directory.join("job-tools");
    let node = write_tool(&job, "node", "20.1.0", 256 * 1024, true)?;
    write_tool(&job, "go", "1.22.0", 256 * 1024, true)?;
    cache
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    let damaged = store_entry(&state, "go", "1.22.0").join("bin/go");
    let mut bytes = fs::read(&damaged).context("harvest did not store go")?;
    bytes[100] ^= 0x01;
    fs::write(&damaged, bytes)?;

    let runtime = DockerRuntime::new(None, None).with_runner_cache(cache);
    let environment = new_environment()?;
    let prepared = runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let tools = runner_tools(&state, environment);
    ensure!(
        tree(&tools.join("node/20.1.0/x64"))? == tree(&node)?,
        "the good entry must be copied as it was harvested"
    );
    ensure!(
        tools.join("node/20.1.0/x64.complete").exists(),
        "a copied entry must get its x64.complete marker"
    );
    ensure!(
        !tools.join("go").join("1.22.0").join("x64").exists()
            && !tools.join("go/1.22.0/x64.complete").exists(),
        "the damaged entry was copied into the runner's tool cache"
    );
    ensure!(
        !store_entry(&state, "go", "1.22.0").exists(),
        "the damaged entry must be evicted from the store"
    );
    ensure!(
        store_entry(&state, "node", "20.1.0").exists(),
        "the good entry must stay in the store"
    );
    for level in [tools.clone(), tools.join("node"), tools.join("node/20.1.0")] {
        ensure!(
            mode(&level)? == 0o777,
            "{} must be mode 0777: {:o}",
            level.display(),
            mode(&level)?
        );
    }

    let started = runtime.call(github_start(environment)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let at_create = mounts_at_create(&directory)?;
    let mounted = at_create
        .get(TOOLS_TARGET)
        .cloned()
        .flatten()
        .with_context(|| format!("no tool cache was mounted: {at_create:?}"))?;
    for path in ["node/20.1.0/x64/bin/node", "node/20.1.0/x64.complete"] {
        ensure!(
            mounted.iter().any(|entry| entry == path),
            "the runner's tool cache must hold what Prepare copied ({path}): {mounted:?}"
        );
    }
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
/// when the job left a file only its own user could read. The stored
/// entry's manifest verifies: the next Prepare copies it into another runner. The runner's folder
/// is gone after Cleanup.
#[tokio::test]
async fn cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed() -> Result<()>
{
    let Some(directory) =
        stand_in("cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let runtime = DockerRuntime::new(None, None).with_runner_cache(offline_cache(&state, PLENTY));
    let environment = new_environment()?;
    start_for_cleanup(&directory, &runtime, environment).await?;
    container_worker_log(&directory, &worker_log(&[]))?;
    // What the job's setup actions left in the runner's tool cache.
    let tools = runner_tools(&state, environment);
    let node = write_tool(&tools, "node", "20.1.0", 128 * 1024, true)?;
    write_tool(&tools, "python", "3.12.1", 128 * 1024, false)?;
    // A process of the job still writes until its container is removed.
    let late = "node/20.1.0/x64/lib/written-as-the-job-ended.txt";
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
    ensure!(
        store_manifest(&state, "node", "20.1.0").exists(),
        "a stored entry must have its manifest"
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

    let next = new_environment()?;
    let prepared = runtime.call(github_prepare(next)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    ensure!(
        tree(&runner_tools(&state, next).join("node/20.1.0/x64"))? == harvested
            && runner_tools(&state, next)
                .join("node/20.1.0/x64.complete")
                .exists(),
        "the harvested entry's manifest must verify, so the next runner gets a copy"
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
#[tokio::test]
async fn a_worker_log_naming_more_actions_than_the_bound_is_read_only_up_to_the_bound() -> Result<()>
{
    let scratch = Scratch::new("worker-log-bound")?;
    let state = scratch.0.join("state");
    let diag = scratch.0.join("_diag");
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
    let small = scratch.0.join("small");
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

/// AC10: the pass removes a runner's tool folder that is older than one hour (by its mtime) and
/// whose environment has no container of the agent; it keeps one whose container is stopped but
/// not yet cleaned up (`docker ps -a`), and one made in the last hour.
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
    Ok(())
}

/// AC10: a Start that fails removes the runner's tool folder Prepare made, as no container holds it
/// and no Cleanup would ever find it.
#[tokio::test]
async fn a_failed_start_removes_the_runner_tool_folder() -> Result<()> {
    let Some(directory) = stand_in("a_failed_start_removes_the_runner_tool_folder")? else {
        return Ok(());
    };
    let state = directory.join("state");
    let cache = offline_cache(&state, PLENTY);
    let job = directory.join("job-tools");
    write_tool(&job, "node", "20.1.0", 4096, true)?;
    cache
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    let runtime = DockerRuntime::new(None, None).with_runner_cache(cache);
    let environment = new_environment()?;
    let prepared = runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let tools = runner_tools(&state, environment);
    ensure!(
        tools.join("node/20.1.0/x64.complete").exists(),
        "Prepare must fill the runner's tool folder"
    );

    fs::write(directory.join("fail-create"), "")?;
    let started = runtime.call(github_start(environment)?).await;
    ensure!(!is_succeeded(&started), "the start must fail: {started:?}");
    ensure!(
        !tools.exists(),
        "a failed Start must remove the runner's tool folder"
    );
    Ok(())
}
