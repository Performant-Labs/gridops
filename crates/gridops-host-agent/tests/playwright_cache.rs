//! The Playwright browser cache (#304): a store of browser builds under
//! `<state dir>/playwright-cache/store/<browser>-<revision>/`, each with its manifest
//! `<browser>-<revision>.sha256` beside it, copied into each GitHub runner's own folder in Prepare
//! (mounted at `/gridops-playwright`, with `PLAYWRIGHT_BROWSERS_PATH` pointing there), harvested
//! from that folder at Cleanup, and checked by an hourly verify-and-prune pass.
//!
//! The Docker side is driven against a stand-in `docker` CLI (its own, so this file merges cleanly
//! with the other Docker tests). The stand-in records every call, the last `docker create`'s
//! arguments and, for each `--mount`, what its source held at that moment. It plays one runner
//! container at a time: `inspect` answers from files the test writes, `rm` writes the job's last
//! file (when the test asks) into each mount source as the container ends, `ps` lists containers
//! from a file (all states only with `-a`), and `run` plays the throwaway containers that empty a
//! folder inside the test's state directory or make it readable (running the agent's own script on
//! it).
//!
//! Store entries are never written by hand: each one comes from a harvest at Cleanup, so the tests
//! fix the manifest's location (`store/<name>.sha256`) and its meaning (the next Prepare copies the
//! entry, the pass keeps it) but not its text.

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
    playwright_cache::{self, PlaywrightCache},
    runner_cache::RunnerCache,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};

/// The runner image every Start here names.
const IMAGE: &str = "registry.example/pl-runner:pinned";
const SOCKET: &str = "/var/run/docker.sock";
/// Where a runner sees its own Playwright folder.
const TARGET: &str = "/gridops-playwright";
/// The variable that points Playwright at it.
const VARIABLE: &str = "PLAYWRIGHT_BROWSERS_PATH";
/// Playwright's own marker of a finished install (playwright-core 1.63.0, `markerFilePath`).
const COMPLETE: &str = "INSTALLATION_COMPLETE";
/// Playwright's marker of a host-dependency check, which is never harvested.
const VALIDATED: &str = "DEPENDENCIES_VALIDATED";
/// The default cap (10 GB): far above anything a test writes.
const PLENTY: u64 = 10 * 1024 * 1024 * 1024;
const MIB: usize = 1024 * 1024;
const MIB_BYTES: u64 = 1024 * 1024;
const STAND_IN_VAR: &str = "STAND_IN_PLAYWRIGHT_CACHE_DOCKER";
/// The id the stand-in gives the one container it creates.
const CONTAINER_ID: &str = "fake-container-id";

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
        std::env::temp_dir().join(format!("gridops-playwright-cache-{}", uuid::Uuid::new_v4()));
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

/// The Playwright cache of the state directory `state`.
fn cache(state: &Path, max_bytes: u64) -> PlaywrightCache {
    PlaywrightCache::new(state.to_path_buf(), max_bytes)
}

/// A runtime whose GitHub runners get the Playwright cache of `state`.
fn cached_runtime(state: &Path) -> DockerRuntime {
    DockerRuntime::new(None, None).with_playwright_cache(cache(state, PLENTY))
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

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::metadata(path)
        .with_context(|| format!("{} is missing", path.display()))?
        .permissions()
        .mode()
        & 0o777)
}

fn playwright_root(state: &Path) -> PathBuf {
    state.join("playwright-cache")
}

fn store(state: &Path) -> PathBuf {
    playwright_root(state).join("store")
}

/// `store/<browser>-<revision>`.
fn store_entry(state: &Path, name: &str) -> PathBuf {
    store(state).join(name)
}

/// `store/<browser>-<revision>.sha256`, beside the entry (#299's suffix; handoff-A finding 1).
fn store_manifest(state: &Path, name: &str) -> PathBuf {
    store(state).join(format!("{name}.sha256"))
}

/// `runners/<environment>`: one runner's own folder, mounted at `/gridops-playwright`.
fn runner_folder(state: &Path, environment: PreparedEnvironmentId) -> PathBuf {
    playwright_root(state)
        .join("runners")
        .join(environment.to_string())
}

/// Writes a Playwright install `<folder>/<name>/` as Playwright lays one out: an executable of
/// `len` bytes, a data file, a relative link to the executable, and, when `complete`, its
/// `INSTALLATION_COMPLETE` marker.
fn write_browser(folder: &Path, name: &str, len: usize, complete: bool) -> Result<PathBuf> {
    let entry = folder.join(name);
    fs::create_dir_all(entry.join("bin"))?;
    fs::create_dir_all(entry.join("lib"))?;
    let executable = entry.join("bin").join("browser");
    fs::write(&executable, noise(name, len))?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    fs::write(entry.join("lib").join("resources.pak"), format!("{name}\n"))?;
    symlink("browser", entry.join("bin").join("browser-alias"))?;
    if complete {
        fs::write(entry.join(COMPLETE), "")?;
    }
    Ok(entry)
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

/// What harvest must store of the install at `entry`: all of it but `DEPENDENCIES_VALIDATED`.
fn harvestable(entry: &Path) -> Result<BTreeMap<String, Node>> {
    let mut nodes = tree(entry)?;
    nodes.remove(VALIDATED);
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

/// Starts a GitHub runner for `environment` and records what Docker would answer to Cleanup's
/// `inspect` of it. Answers the `docker create` arguments.
async fn start_for_cleanup(
    directory: &Path,
    runtime: &DockerRuntime,
    environment: PreparedEnvironmentId,
) -> Result<Vec<String>> {
    let started = runtime.call(github_start(environment)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let created = take_created(directory);
    inspect_like_docker(directory, &created, environment)?;
    Ok(created)
}

/// One runner's whole life with the Playwright cache of `state`: Start, then `job` writes into the
/// runner's own folder (answering what it wants to keep), then Cleanup, which harvests that
/// folder into the store. How every test fills the store.
async fn harvest_through_cleanup<T>(
    directory: &Path,
    state: &Path,
    job: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    let runtime = cached_runtime(state);
    let environment = new_environment()?;
    start_for_cleanup(directory, &runtime, environment).await?;
    let kept = job(&runner_folder(state, environment))?;
    let cleaned = runtime.call(cleanup_request(environment)?).await;
    ensure!(is_succeeded(&cleaned), "cleanup: {cleaned:?}");
    Ok(kept)
}

/// Design "Setting": only the exact value `on` of `GRIDOPS_AGENT_PLAYWRIGHT_CACHE` turns the
/// cache on, and `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` defaults to 10.
#[test]
fn only_the_value_on_turns_the_playwright_cache_on_and_its_cap_defaults_to_10_gb() {
    assert!(playwright_cache::enabled(Some("on")));
    for off in [None, Some(""), Some("off"), Some("ON"), Some("1")] {
        assert!(
            !playwright_cache::enabled(off),
            "{off:?} must leave the Playwright cache off"
        );
    }
    assert_eq!(playwright_cache::DEFAULT_MAX_GB, 10);
}

/// AC1 and Design "Runners": a runtime without the cache creates a GitHub runner exactly as today.
/// With it, the same Start adds only, before the image, the runner's own folder (made at Start when
/// Prepare made none, mode 0777, present at create) bind-mounted read-write with `--mount` at
/// `/gridops-playwright`, and `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright`: exactly what
/// `runner_args` answers. A GitLab runner gets none of it.
#[tokio::test]
async fn a_github_runner_gets_only_the_playwright_mount_and_variable() -> Result<()> {
    let Some(directory) = stand_in("a_github_runner_gets_only_the_playwright_mount_and_variable")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let environment = new_environment()?;
    let request = github_start(environment)?;
    let forbidden = ["gridops-playwright", "playwright-cache", VARIABLE];

    let plain = DockerRuntime::new(None, None).call(request.clone()).await;
    ensure!(is_succeeded(&plain), "plain start: {plain:?}");
    let plain = take_created(&directory);
    ensure!(!plain.is_empty(), "the plain start created no container");
    for name in forbidden {
        ensure!(
            !plain.iter().any(|arg| arg.contains(name)),
            "a runtime without the Playwright cache passed {name}: {plain:?}"
        );
    }

    let cached = cached_runtime(&state).call(request).await;
    ensure!(is_succeeded(&cached), "cached start: {cached:?}");
    let cached = take_created(&directory);
    let image_at = cached
        .iter()
        .position(|arg| arg == IMAGE)
        .with_context(|| format!("no image in {cached:?}"))?;
    let is_cache_pair = |flag: &str, value: &str| match flag {
        "-e" | "--env" => value.starts_with(&format!("{VARIABLE}=")),
        "--mount" | "-v" | "--volume" => value.contains("gridops-playwright"),
        _ => false,
    };
    let (mut rest, mut ours) = (Vec::new(), Vec::new());
    let mut index = 0;
    while index < cached.len() {
        let flag = &cached[index];
        match cached.get(index + 1) {
            Some(value) if index < image_at && is_cache_pair(flag, value) => {
                ensure!(
                    !matches!(flag.as_str(), "-v" | "--volume"),
                    "the Playwright folder must be mounted with --mount, not {flag} {value}: a -v lets the daemon create a missing source as root"
                );
                ours.extend([flag.clone(), value.clone()]);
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
        "the Playwright cache changed more than its own arguments (or put them after the image)\nplain:  {plain:?}\ncached: {cached:?}"
    );
    ensure!(
        ours == cache(&state, PLENTY).runner_args(environment),
        "Start must add exactly runner_args: {ours:?}"
    );
    let variables: Vec<&String> = ours
        .chunks(2)
        .filter(|pair| matches!(pair[0].as_str(), "-e" | "--env"))
        .map(|pair| &pair[1])
        .collect();
    ensure!(
        variables == [&format!("{VARIABLE}={TARGET}")],
        "the runner must get exactly {VARIABLE}={TARGET}: {ours:?}"
    );
    let mounts: Vec<&String> = ours
        .chunks(2)
        .filter(|pair| pair[0] == "--mount")
        .map(|pair| &pair[1])
        .collect();
    ensure!(
        mounts.len() == 1,
        "the runner must get exactly one Playwright mount: {ours:?}"
    );
    let folder = runner_folder(&state, environment);
    let fields = mount_fields(mounts[0]);
    ensure!(
        mount_field(&fields, &["type"]) == Some("bind")
            && mount_field(&fields, &["source", "src"]) == folder.to_str()
            && mount_field(&fields, &["target", "destination", "dst"]) == Some(TARGET)
            && !is_read_only(&fields),
        "{TARGET} must be a read-write bind mount of {}: {}",
        folder.display(),
        mounts[0]
    );
    let at_create = mounts_at_create(&directory)?;
    ensure!(
        matches!(at_create.get(TARGET), Some(Some(_))),
        "the runner's Playwright folder must exist when the runner is created: {at_create:?}"
    );
    ensure!(
        mode(&folder)? == 0o777,
        "the runner's Playwright folder must be mode 0777, as a non-root job may write it: {:o}",
        mode(&folder)?
    );

    let gitlab = DockerRuntime::new(None, Some(SOCKET.to_owned()))
        .with_playwright_cache(cache(&state, PLENTY))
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

/// AC2: Prepare copies each store entry into the runner's own folder while hashing it. An entry
/// with one changed file, and one with no manifest, are evicted from the store and not copied; a
/// good one is copied as it was harvested (links kept as links), with Playwright's
/// `INSTALLATION_COMPLETE` marker in the copy. Start then mounts exactly that folder.
#[tokio::test]
async fn prepare_copies_only_browsers_that_match_their_manifest() -> Result<()> {
    let Some(directory) = stand_in("prepare_copies_only_browsers_that_match_their_manifest")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let chromium = harvest_through_cleanup(&directory, &state, |folder| {
        let chromium = write_browser(folder, "chromium-1228", 256 * 1024, true)?;
        write_browser(folder, "firefox-5678", 256 * 1024, true)?;
        harvestable(&chromium)
    })
    .await?;
    let damaged = store_entry(&state, "firefox-5678").join("bin/browser");
    let mut bytes = fs::read(&damaged).context("harvest did not store firefox-5678")?;
    bytes[100] ^= 0x01;
    fs::write(&damaged, bytes)?;
    // An entry with no manifest: what a crash between harvest's two renames leaves.
    write_browser(&store(&state), "webkit-2100", 4096, true)?;

    let runtime = cached_runtime(&state);
    let environment = new_environment()?;
    let prepared = runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let folder = runner_folder(&state, environment);
    ensure!(
        tree(&folder.join("chromium-1228"))? == chromium,
        "the good entry must be copied as it was harvested"
    );
    ensure!(
        fs::symlink_metadata(folder.join("chromium-1228").join(COMPLETE))
            .is_ok_and(|metadata| metadata.is_file()),
        "the copy must hold Playwright's {COMPLETE} marker, or Playwright downloads it again"
    );
    for name in ["firefox-5678", "webkit-2100"] {
        ensure!(
            fs::symlink_metadata(folder.join(name)).is_err(),
            "{name} does not match a manifest and was copied into the runner's folder: {:?}",
            names_in(&folder)
        );
        ensure!(
            fs::symlink_metadata(store_entry(&state, name)).is_err()
                && fs::symlink_metadata(store_manifest(&state, name)).is_err(),
            "{name} does not match a manifest and must be evicted from the store: {:?}",
            names_in(&store(&state))
        );
    }
    ensure!(
        tree(&store_entry(&state, "chromium-1228"))? == chromium
            && store_manifest(&state, "chromium-1228").is_file(),
        "the good entry must stay in the store with its manifest"
    );
    ensure!(
        mode(&folder)? == 0o777,
        "the runner's Playwright folder must be mode 0777: {:o}",
        mode(&folder)?
    );

    let started = runtime.call(github_start(environment)?).await;
    ensure!(is_succeeded(&started), "start: {started:?}");
    let at_create = mounts_at_create(&directory)?;
    let mounted = at_create
        .get(TARGET)
        .cloned()
        .flatten()
        .with_context(|| format!("no Playwright folder was mounted: {at_create:?}"))?;
    for path in [
        "chromium-1228/bin/browser".to_owned(),
        format!("chromium-1228/{COMPLETE}"),
    ] {
        ensure!(
            mounted.contains(&path),
            "the runner's Playwright folder must hold what Prepare copied ({path}): {mounted:?}"
        );
    }
    Ok(())
}

/// AC3 and Design "Harvest at cleanup": after `docker rm`, Cleanup stores each install in the
/// runner's folder that has Playwright's `INSTALLATION_COMPLETE` marker (one whose marker the job
/// wrote as its container ended too), leaving out `DEPENDENCIES_VALIDATED`, with a manifest beside
/// it that verifies: the next Prepare copies every one into another runner. A partial install (no
/// marker) is not stored, and goes with the runner's folder.
#[tokio::test]
async fn cleanup_harvests_only_complete_browsers_after_the_container_is_removed() -> Result<()> {
    let Some(directory) =
        stand_in("cleanup_harvests_only_complete_browsers_after_the_container_is_removed")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let runtime = cached_runtime(&state);
    let environment = new_environment()?;
    start_for_cleanup(&directory, &runtime, environment).await?;
    // What the job's `npx playwright install` and its tests left in the runner's folder.
    let folder = runner_folder(&state, environment);
    let chromium = write_browser(&folder, "chromium-1228", 128 * 1024, true)?;
    fs::write(chromium.join(VALIDATED), "")?;
    let ffmpeg = write_browser(&folder, "ffmpeg-1011", 16 * 1024, true)?;
    write_browser(&folder, "firefox-5678", 128 * 1024, false)?;
    // A download that finishes as the job ends: its marker is written as the container goes.
    let webkit = write_browser(&folder, "webkit-2100", 64 * 1024, false)?;
    fs::write(
        directory.join("written-at-exit"),
        format!("webkit-2100/{COMPLETE}"),
    )?;
    let expected = [
        ("chromium-1228", harvestable(&chromium)?),
        ("ffmpeg-1011", harvestable(&ffmpeg)?),
        ("webkit-2100", {
            let mut nodes = harvestable(&webkit)?;
            nodes.insert(
                COMPLETE.to_owned(),
                Node::File {
                    sha256: sha256_hex(b"written as the job ended\n"),
                    executable: false,
                },
            );
            nodes
        }),
    ];

    let cleaned = runtime.call(cleanup_request(environment)?).await;
    ensure!(is_succeeded(&cleaned), "cleanup: {cleaned:?}");
    for (name, nodes) in &expected {
        ensure!(
            tree(&store_entry(&state, name))? == *nodes,
            "{name} must be stored as the job left it when its container was removed (harvest runs after docker rm), without {VALIDATED}"
        );
        ensure!(
            store_manifest(&state, name).is_file(),
            "{name} must have its manifest beside it in the store"
        );
    }
    let manifest = fs::read_to_string(store_manifest(&state, "chromium-1228"))?;
    ensure!(
        manifest.contains(COMPLETE) && !manifest.contains(VALIDATED),
        "the manifest must list the install's own files and leave out {VALIDATED}:\n{manifest}"
    );
    ensure!(
        fs::symlink_metadata(store_entry(&state, "firefox-5678")).is_err()
            && fs::symlink_metadata(store_manifest(&state, "firefox-5678")).is_err(),
        "an install with no {COMPLETE} marker was harvested: {:?}",
        names_in(&store(&state))
    );
    ensure!(
        fs::symlink_metadata(&folder).is_err(),
        "Cleanup must remove the runner's folder, partial install and all"
    );

    let next = new_environment()?;
    let prepared = runtime.call(github_prepare(next)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    for (name, nodes) in &expected {
        ensure!(
            tree(&runner_folder(&state, next).join(name))? == *nodes,
            "{name}'s manifest must verify, so the next runner gets a copy"
        );
    }
    Ok(())
}

/// AC4 and Design "Untrusted job output": harvest never follows a link and refuses, whole, an
/// install holding an absolute link, a link that leads outside it, or a FIFO; one whose marker is
/// not a regular file; a top-level link to an install elsewhere; and every directory whose name is
/// not `^[a-z_]+-[0-9]+$`. A good install's links (even one to its own folder) are stored as
/// links, Playwright's underscore names are taken, and nothing a link leads to is touched.
#[tokio::test]
async fn harvest_refuses_escaping_links_special_files_and_names_off_the_pattern() -> Result<()> {
    let Some(directory) =
        stand_in("harvest_refuses_escaping_links_special_files_and_names_off_the_pattern")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let outside = directory.join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("secret"), "not the job's\n")?;
    let elsewhere = write_browser(&outside, "chromium-9999", 4096, true)?;
    let elsewhere_before = tree(&elsewhere)?;

    let (good, shell) = harvest_through_cleanup(&directory, &state, |folder| {
        let good = write_browser(folder, "chromium-1228", 4096, true)?;
        symlink(".", good.join("lib/here"))?;
        let shell = write_browser(folder, "chromium_headless_shell-1228", 4096, true)?;

        let absolute = write_browser(folder, "firefox-5678", 4096, true)?;
        symlink(outside.join("secret"), absolute.join("lib/secret"))?;
        let escaping = write_browser(folder, "webkit-2100", 4096, true)?;
        symlink("../..", escaping.join("lib/up"))?;
        let special = write_browser(folder, "ffmpeg-1011", 4096, true)?;
        let fifo = Command::new("mkfifo")
            .arg(special.join("lib/pipe"))
            .status()?;
        ensure!(fifo.success(), "mkfifo failed");
        let linked_marker = write_browser(folder, "firefox-1111", 4096, false)?;
        symlink(elsewhere.join(COMPLETE), linked_marker.join(COMPLETE))?;
        let folder_marker = write_browser(folder, "webkit-3333", 4096, false)?;
        fs::create_dir(folder_marker.join(COMPLETE))?;
        symlink(&elsewhere, folder.join("chromium-9999"))?;
        for name in [
            "Chromium-1300",
            "chromium-13a0",
            "chromium-",
            "-1300",
            "chromium1300",
            "chromium2-1300",
            "chromium-1300-beta",
            "chromium-headless-shell-1300",
            "chromium-1300.sha256",
            ".links",
        ] {
            write_browser(folder, name, 1024, true)?;
        }
        Ok((tree(&good)?, tree(&shell)?))
    })
    .await?;

    ensure!(
        names_in(&store(&state))
            == [
                "chromium-1228",
                "chromium-1228.sha256",
                "chromium_headless_shell-1228",
                "chromium_headless_shell-1228.sha256",
            ],
        "only the two good installs may be stored: {:?}",
        names_in(&store(&state))
    );
    ensure!(
        tree(&store_entry(&state, "chromium-1228"))? == good,
        "the good install must be stored with its links as links"
    );
    ensure!(
        tree(&store_entry(&state, "chromium_headless_shell-1228"))? == shell,
        "Playwright's chromium_headless_shell-<revision> must be stored"
    );
    ensure!(
        fs::read_to_string(outside.join("secret"))? == "not the job's\n"
            && tree(&elsewhere)? == elsewhere_before,
        "harvest and Cleanup must leave what a link leads to alone"
    );
    Ok(())
}

/// Writes a Chromium install `<folder>/<name>/<build>/` shaped as `npx playwright install chromium`
/// (playwright-core 1.63.0, revision 1243) leaves one: executables 0755, data 0644, both markers,
/// no links, and `deb.deps` and `rpm.deps` unpacked with mode 0600. Here they are made 0000, so the
/// test's own user cannot read them either, as the agent cannot read the job user's 0600 files.
/// Answers the install and what harvest must store of it, read before those two were closed.
fn write_real_chromium(
    folder: &Path,
    name: &str,
    build: &str,
    executable: &str,
) -> Result<(PathBuf, BTreeMap<String, Node>)> {
    let entry = folder.join(name);
    let bin = entry.join(build);
    for sub in ["locales", "hyphen-data", "resources"] {
        fs::create_dir_all(bin.join(sub))?;
    }
    for (file, mode, len) in [
        (executable, 0o755, 64 * 1024),
        ("chrome_crashpad_handler", 0o755, 4096),
        ("libEGL.so", 0o755, 4096),
        ("icudtl.dat", 0o644, 8192),
        ("ABOUT", 0o644, 64),
        ("locales/en-US.pak", 0o644, 2048),
        ("hyphen-data/hyph-en-us.hyb", 0o644, 1024),
        ("deb.deps", 0o600, 512),
        ("rpm.deps", 0o600, 512),
    ] {
        let path = bin.join(file);
        fs::write(&path, noise(&format!("{name}/{file}"), len))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
    }
    fs::write(entry.join(COMPLETE), "")?;
    fs::write(entry.join(VALIDATED), "")?;
    let nodes = harvestable(&entry)?;
    for file in ["deb.deps", "rpm.deps"] {
        fs::set_permissions(bin.join(file), fs::Permissions::from_mode(0o000))?;
    }
    Ok((entry, nodes))
}

/// The defect seen on the first Chromium job with the cache on: the job's user unpacks Chromium's
/// `deb.deps` and `rpm.deps` readable only by itself, so the agent could not read them and refused
/// both Chromium installs, harvesting only ffmpeg. Cleanup now first makes the runner's folder
/// readable with a throwaway container of the runner's image (after `docker rm`), so both
/// installs are stored whole and verify for the next runner. That step follows no link: a file
/// outside the folder that a link in it leads to keeps its mode, and that install is still
/// refused.
#[tokio::test]
async fn cleanup_harvests_chromium_installs_with_files_only_the_job_user_could_read() -> Result<()>
{
    let Some(directory) =
        stand_in("cleanup_harvests_chromium_installs_with_files_only_the_job_user_could_read")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let outside = directory.join("outside");
    fs::create_dir(&outside)?;
    let private = outside.join("private");
    fs::write(&private, "not the job's\n")?;
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600))?;

    let expected = harvest_through_cleanup(&directory, &state, |folder| {
        let (_, chromium) =
            write_real_chromium(folder, "chromium-1243", "chrome-linux64", "chrome")?;
        let (_, shell) = write_real_chromium(
            folder,
            "chromium_headless_shell-1243",
            "chrome-headless-shell-linux64",
            "chrome-headless-shell",
        )?;
        let escaping = write_browser(folder, "firefox-5678", 4096, true)?;
        symlink(&private, escaping.join("lib/private"))?;
        Ok([
            ("chromium-1243", chromium),
            ("chromium_headless_shell-1243", shell),
        ])
    })
    .await?;

    let calls = fs::read_to_string(directory.join("calls"))?;
    ensure!(
        calls
            .lines()
            .any(|call| call.starts_with("run ") && call.contains("chmod")),
        "Cleanup must make the runner's folder readable with a throwaway container:\n{calls}"
    );
    ensure!(
        names_in(&store(&state))
            == [
                "chromium-1243",
                "chromium-1243.sha256",
                "chromium_headless_shell-1243",
                "chromium_headless_shell-1243.sha256",
            ],
        "both Chromium installs, and only they, must be stored: {:?}",
        names_in(&store(&state))
    );
    for (name, nodes) in &expected {
        ensure!(
            tree(&store_entry(&state, name))? == *nodes,
            "{name} must be stored whole, deb.deps and rpm.deps included"
        );
    }
    ensure!(
        mode(&private)? & 0o777 == 0o600,
        "making the folder readable must not follow a link out of it"
    );

    let runtime = cached_runtime(&state);
    let next = new_environment()?;
    let prepared = runtime.call(github_prepare(next)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    for (name, nodes) in &expected {
        ensure!(
            tree(&runner_folder(&state, next).join(name))? == *nodes,
            "{name}'s manifest must verify, so the next runner gets a copy"
        );
    }
    Ok(())
}

/// Design "Integrity, expiry and cap", and AC5's expiry: the hourly pass re-hashes every store
/// entry and evicts one with a changed file (`hash-mismatch`), one with no manifest
/// (`no-manifest`), and one harvested over 30 days ago by its manifest's mtime (`expired`), not by
/// the entry folder's. It keeps one harvested 29 days ago.
#[tokio::test]
async fn the_pass_evicts_damaged_unrecorded_and_expired_browsers() -> Result<()> {
    let Some(directory) = stand_in("the_pass_evicts_damaged_unrecorded_and_expired_browsers")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    harvest_through_cleanup(&directory, &state, |folder| {
        for name in [
            "chromium-1228",
            "firefox-5678",
            "webkit-2100",
            "ffmpeg-1011",
        ] {
            write_browser(folder, name, 4096, true)?;
        }
        Ok(())
    })
    .await?;
    set_mtime(&store_manifest(&state, "firefox-5678"), ago(days(31))?)?;
    set_mtime(&store_manifest(&state, "webkit-2100"), ago(days(29))?)?;
    set_mtime(&store_entry(&state, "webkit-2100"), ago(days(40))?)?;
    fs::write(
        store_entry(&state, "chromium-1228").join("lib/resources.pak"),
        "changed after harvest\n",
    )?;
    fs::remove_file(store_manifest(&state, "ffmpeg-1011"))?;

    docker::check_playwright_cache(&cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the pass: {error:?}"))?;
    for (what, name) in [
        ("an entry with a changed file", "chromium-1228"),
        ("an entry harvested 31 days ago", "firefox-5678"),
        ("an entry with no manifest", "ffmpeg-1011"),
    ] {
        ensure!(
            fs::symlink_metadata(store_entry(&state, name)).is_err()
                && fs::symlink_metadata(store_manifest(&state, name)).is_err(),
            "{what} ({name}) must be evicted with its manifest: {:?}",
            names_in(&store(&state))
        );
    }
    ensure!(
        store_entry(&state, "webkit-2100").is_dir()
            && store_manifest(&state, "webkit-2100").is_file(),
        "an entry harvested 29 days ago must be kept, however old its folder's mtime: {:?}",
        names_in(&store(&state))
    );
    Ok(())
}

/// AC5: over `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` the pass evicts the oldest-harvested entries
/// first (by the manifest's mtime, not the entry folder's), until under 90% of the cap. It measures
/// only `playwright-cache/store/`: a running runner's own folder and the agent's staging neither
/// count nor are touched, and nothing outside `playwright-cache/` (the runner cache's store, the
/// Git and package caches) is ever touched.
#[tokio::test]
async fn over_the_cap_the_pass_evicts_the_oldest_harvested_browsers_and_nothing_else() -> Result<()>
{
    let Some(directory) =
        stand_in("over_the_cap_the_pass_evicts_the_oldest_harvested_browsers_and_nothing_else")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    harvest_through_cleanup(&directory, &state, |folder| {
        for name in ["chromium-1228", "firefox-5678", "webkit-2100"] {
            write_browser(folder, name, MIB, true)?;
        }
        Ok(())
    })
    .await?;
    // Harvested in an order, and with folder mtimes, that disagree with each other.
    for (name, harvested, folder) in [
        ("chromium-1228", 2, 25),
        ("firefox-5678", 20, 1),
        ("webkit-2100", 10, 5),
    ] {
        set_mtime(&store_manifest(&state, name), ago(days(harvested))?)?;
        set_mtime(&store_entry(&state, name), ago(days(folder))?)?;
    }
    // Beside the store: none of it counts, none of it is touched.
    let busy = new_environment()?;
    let busy_folder = runner_folder(&state, busy);
    fs::create_dir_all(&busy_folder)?;
    fs::write(busy_folder.join("big"), noise("busy", 3 * MIB))?;
    fs::write(directory.join("ps-output"), format!("running {busy}\n"))?;
    let staging = playwright_root(&state).join("staging").join("harvest-now");
    fs::create_dir_all(&staging)?;
    fs::write(staging.join("big"), noise("staging", 3 * MIB))?;
    let outside = [
        state.join("runner-cache/tools/store/node/20.1.0/x64/bin/node"),
        state.join("git-cache/mirror.pack"),
        state.join("package-cache/npm/_cacache.bin"),
    ];
    for path in &outside {
        fs::create_dir_all(path.parent().context("a file has a folder")?)?;
        fs::write(path, noise("outside", 3 * MIB))?;
    }

    // About 3 MiB measured against 2.8 MiB: evicting the oldest harvest is enough.
    docker::check_playwright_cache(&cache(&state, 28 * MIB_BYTES / 10))
        .await
        .map_err(|error| anyhow!("the first pass: {error:?}"))?;
    ensure!(
        fs::symlink_metadata(store_entry(&state, "firefox-5678")).is_err(),
        "the oldest-harvested entry must be evicted first: {:?}",
        names_in(&store(&state))
    );
    ensure!(
        store_entry(&state, "chromium-1228").is_dir()
            && store_entry(&state, "webkit-2100").is_dir(),
        "only the oldest harvest was needed to get under 90% of the cap: {:?}",
        names_in(&store(&state))
    );

    // About 2 MiB against 1.8 MiB: the next oldest goes, the newest stays.
    docker::check_playwright_cache(&cache(&state, 18 * MIB_BYTES / 10))
        .await
        .map_err(|error| anyhow!("the second pass: {error:?}"))?;
    ensure!(
        fs::symlink_metadata(store_entry(&state, "webkit-2100")).is_err(),
        "the next-oldest harvest must be evicted next: {:?}",
        names_in(&store(&state))
    );
    ensure!(
        store_entry(&state, "chromium-1228").is_dir(),
        "the newest harvest was not needed to get under 90% of the cap: {:?}",
        names_in(&store(&state))
    );

    ensure!(
        busy_folder.join("big").exists(),
        "a running runner's own folder is never evicted"
    );
    for path in &outside {
        ensure!(
            path.exists(),
            "the pass touched {}, outside playwright-cache/",
            path.display()
        );
    }
    Ok(())
}

/// Design "Integrity, expiry and cap" (#299's orphan rules): the pass removes a runner's folder
/// that is older than one hour (by its mtime) and whose environment has no container of the agent;
/// it keeps one whose container is stopped but not yet cleaned up (`docker ps -a`), and one made in
/// the last hour.
#[tokio::test]
async fn the_pass_removes_only_stale_playwright_folders_with_no_container() -> Result<()> {
    let Some(directory) =
        stand_in("the_pass_removes_only_stale_playwright_folders_with_no_container")?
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
        let folder = runner_folder(&state, environment);
        write_browser(&folder, "chromium-1228", 4096, true)?;
        fs::write(folder.join(format!("left-by-{environment}")), "")?;
        set_mtime(&folder, ago(age)?)?;
    }
    fs::write(directory.join("ps-output"), format!("exited {stopped}\n"))?;

    docker::check_playwright_cache(&cache(&state, PLENTY))
        .await
        .map_err(|error| anyhow!("the pass: {error:?}"))?;
    let left = files_under(&playwright_root(&state))?;
    ensure!(
        !left
            .iter()
            .any(|path| path.ends_with(&format!("left-by-{orphan}"))),
        "a runner folder older than an hour with no container must be removed (not moved): {left:?}"
    );
    for (what, environment) in [
        (
            "a stopped container still owns its folder until Cleanup",
            stopped,
        ),
        ("a folder made in the last hour must be kept", fresh),
    ] {
        ensure!(
            runner_folder(&state, environment)
                .join(format!("left-by-{environment}"))
                .exists(),
            "{what}: {left:?}"
        );
    }
    Ok(())
}

/// Engineering rule 3: a Start that fails removes the runner's Playwright folder Prepare filled, as
/// no container holds it and no Cleanup would ever find it.
#[tokio::test]
async fn a_failed_start_removes_the_playwright_folder() -> Result<()> {
    let Some(directory) = stand_in("a_failed_start_removes_the_playwright_folder")? else {
        return Ok(());
    };
    let state = directory.join("state");
    harvest_through_cleanup(&directory, &state, |folder| {
        write_browser(folder, "chromium-1228", 4096, true).map(|_| ())
    })
    .await?;
    let runtime = cached_runtime(&state);
    let environment = new_environment()?;
    let prepared = runtime.call(github_prepare(environment)?).await;
    ensure!(is_succeeded(&prepared), "prepare: {prepared:?}");
    let folder = runner_folder(&state, environment);
    ensure!(
        folder.join("chromium-1228").join(COMPLETE).exists(),
        "Prepare must fill the runner's Playwright folder"
    );

    fs::write(directory.join("fail-create"), "")?;
    let started = runtime.call(github_start(environment)?).await;
    ensure!(!is_succeeded(&started), "the start must fail: {started:?}");
    ensure!(
        fs::symlink_metadata(&folder).is_err(),
        "a failed Start must remove the runner's Playwright folder"
    );
    Ok(())
}

/// Engineering rules 3 and 4, both caches on: one GitHub Start gets the runner cache's and the
/// Playwright cache's mounts (it takes both locks), and Cleanup harvests into both stores and
/// removes both of the runner's own folders.
#[tokio::test]
async fn with_the_runner_cache_too_a_runner_gets_both_and_cleanup_clears_both_folders() -> Result<()>
{
    let Some(directory) =
        stand_in("with_the_runner_cache_too_a_runner_gets_both_and_cleanup_clears_both_folders")?
    else {
        return Ok(());
    };
    let state = directory.join("state");
    let runtime = DockerRuntime::new(None, None)
        .with_runner_cache(
            RunnerCache::new(state.clone(), PLENTY)
                .with_upstream(format!("file://{}/no-upstream", state.display())),
        )
        .with_playwright_cache(cache(&state, PLENTY));
    let environment = new_environment()?;
    let created = start_for_cleanup(&directory, &runtime, environment).await?;
    for variable in [
        format!("{VARIABLE}={TARGET}"),
        "RUNNER_TOOL_CACHE=".to_owned(),
    ] {
        ensure!(
            created.iter().any(|arg| arg.starts_with(&variable)),
            "a runner with both caches must get {variable}: {created:?}"
        );
    }
    let browsers = runner_folder(&state, environment);
    write_browser(&browsers, "chromium-1228", 4096, true)?;
    let tools = state
        .join("runner-cache/tools/runners")
        .join(environment.to_string());
    fs::create_dir_all(tools.join("node/20.1.0/x64/bin"))?;
    fs::write(tools.join("node/20.1.0/x64/bin/node"), noise("node", 4096))?;
    fs::write(tools.join("node/20.1.0/x64.complete"), "")?;

    let cleaned = runtime.call(cleanup_request(environment)?).await;
    ensure!(is_succeeded(&cleaned), "cleanup: {cleaned:?}");
    ensure!(
        store_entry(&state, "chromium-1228").is_dir(),
        "Cleanup must harvest the browsers"
    );
    ensure!(
        state
            .join("runner-cache/tools/store/node/20.1.0/x64")
            .is_dir(),
        "Cleanup must still harvest the tools"
    );
    for (what, folder) in [("Playwright", &browsers), ("tool", &tools)] {
        ensure!(
            fs::symlink_metadata(folder).is_err(),
            "Cleanup must remove the runner's {what} folder {}",
            folder.display()
        );
    }
    Ok(())
}
