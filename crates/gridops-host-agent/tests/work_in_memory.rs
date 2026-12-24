//! #414: a pool can keep its jobs' work folder in memory.
//!
//! The work folder of a GitHub runner that shares the Docker socket is a volume of Docker's `local`
//! driver (`type=tmpfs`, capped), one per runner, mounted at the usual path. On the host that path
//! is a link to the volume, so a container the job starts through the socket sees the same files.
//! Whatever stands in the way leads to today's folder on disk, a running job and one log line.
//!
//! Two halves:
//! - against a stand-in `docker` (CI runs these): the arguments, which runner gets it, every
//!   fallback, and that nothing is left behind;
//! - on a real daemon (`--ignored`, as `in_memory_tmp.rs`): what a job sees, siblings, a full
//!   folder, what Cleanup and the start-up sweep leave, and the runner cache's harvest.
//!
//! The real ones use a test-owned state folder, image and pool names, and only ever remove what
//! carries the random environment id of a runner they started themselves.
//!
//! The runtime runs `docker` from `PATH`, which a test can't change for its own process, so each
//! test reruns itself with a `docker` of its own first on it (the `docker_runtime.rs` pattern).

use std::{
    collections::HashSet,
    fs,
    io::Write,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gridops_core::{
    fleet::{
        Architecture, CiTarget, ExecutionOs, ExternalId, GitlabConnectionId, ResourceRequest,
        RuntimeKind,
        ids::{BootstrapReference, PreparedEnvironmentId, ProfileId, Revision, UpstreamText},
        protocol::{
            agent::{
                AgentOperation, LocalResourceIdentity, PrepareEnvironment, PreparedWorkload,
                RunnerMode, StartRunner,
            },
            primitives::{ImageReference, WireTimestamp},
        },
    },
    provisioning::GITLAB_READY_MARKER,
};
use gridops_host_agent::{
    docker::DockerRuntime,
    helper::{Bootstrap, HelperRequest, HelperResponse, RuntimeHelper as _, StartRemains},
    runner_cache::{BYTES_PER_GB, RunnerCache},
};
use serde_json::json;
use uuid::Uuid;

const SETTING: &str = "GRIDOPS_AGENT_WORK_IN_MEMORY";
/// The label of the runner containers, whose value is the runner's environment.
const LABEL: &str = "io.gridops.fleet.environment";
const IMAGE: &str = "registry.example/runner:ci";
/// The id the stand-in gives for [`IMAGE`].
const IMAGE_HEX: &str = "2f529cfa0d48433f3bd3f5c0723cb7bf34de2096d7dbec805c10f81048b19491";
const SOCKET: &str = "/var/run/docker.sock";
/// The issue's suggested first values.
const LIMIT_MIB: u64 = 5120;
const CAP_MIB: u64 = 2560;
/// What a runner's processes must keep of its memory limit.
const PROCESSES_MIB: u64 = 1536;
/// What must stay available on the host beside the runner's whole limit: the runner's test database
/// in memory (1,280 MiB) and the Git cache's memory (1 GiB, #406), which come on top of the limit.
const RESERVE_MIB: u64 = 2304;
const PLENTY_MIB: u64 = 1_000_000;

// ---------------------------------------------------------------------------------------------
// Runners
// ---------------------------------------------------------------------------------------------

/// A GitHub JIT config as GitHub makes it: base64 of the runner's files, each base64 again.
fn jit(name: &str) -> String {
    let runner = json!({"agentName": name, "githubUrl": "https://github.com/example/repository"});
    let files = json!({".runner": STANDARD.encode(runner.to_string())});
    json!({"kind": "github_jit", "jit_config": STANDARD.encode(files.to_string())}).to_string()
}

fn registration(name: &str) -> String {
    json!({
        "kind": "github_registration", "token": "fake-registration-token",
        "url": "https://github.com/example/repository", "name": name,
        "labels": ["linux"], "group": null,
    })
    .to_string()
}

#[derive(Clone)]
struct Runner {
    environment: PreparedEnvironmentId,
    material: String,
    gitlab: bool,
    mode: RunnerMode,
    socket: bool,
    limit_mib: u64,
    tmp_mib: Option<u64>,
    image: String,
}

impl Runner {
    /// An ephemeral GitHub runner named `name` that shares the socket, with the suggested limit.
    fn named(name: &str) -> Result<Self> {
        Ok(Self {
            environment: PreparedEnvironmentId::try_new(Uuid::new_v4())?,
            material: jit(name),
            gitlab: false,
            mode: RunnerMode::Ephemeral,
            socket: true,
            limit_mib: LIMIT_MIB,
            tmp_mib: None,
            image: IMAGE.to_owned(),
        })
    }

    fn container(&self) -> String {
        format!("gridops-{}", self.environment)
    }

    fn prepared(&self) -> Result<PrepareEnvironment> {
        let target = if self.gitlab {
            CiTarget::GitlabProject {
                connection_id: GitlabConnectionId::new("gitlab-connection-1")?,
                project_id: ExternalId::new(42)?,
            }
        } else {
            CiTarget::GithubRepository {
                installation_id: ExternalId::new(1)?,
                repository_id: ExternalId::new(1)?,
            }
        };
        let mut configuration = json!({"requires_docker_socket": self.socket});
        if let Some(mib) = self.tmp_mib {
            configuration["in_memory_tmp_mib"] = json!(mib);
        }
        Ok(PrepareEnvironment {
            execution_profile_id: ProfileId::try_new(Uuid::from_u128(1))?,
            profile_revision: Revision::new(1)?,
            workload: PreparedWorkload::CiRunner,
            target,
            runtime_kind: RuntimeKind::Docker,
            execution_os: ExecutionOs::Linux,
            architecture: Architecture::X64,
            mode: self.mode,
            image: ImageReference::try_from(self.image.clone())?,
            labels: Vec::new(),
            configuration: serde_json::from_value(configuration)?,
            resource_request: ResourceRequest::new(2_000, self.limit_mib, 0)?,
            allocation_ids: Vec::new(),
        })
    }

    async fn start(&self, runtime: &DockerRuntime) -> Result<HelperResponse> {
        let prepared = self.prepared()?;
        let start = StartRunner {
            prepared_environment_id: self.environment,
            execution_profile_id: prepared.execution_profile_id,
            profile_revision: prepared.profile_revision,
            bootstrap_reference: BootstrapReference::try_new(Uuid::new_v4())?,
            bootstrap_expires_at: WireTimestamp::from_millis(gridops_core::now_millis())?,
            resource_request: prepared.resource_request,
            allocation_ids: Vec::new(),
        };
        Ok(runtime
            .call(HelperRequest {
                environment_id: Some(self.environment),
                docker_socket: self.socket,
                prepared: Some(prepared),
                bootstrap: Some(Bootstrap(self.material.clone())),
                operation: AgentOperation::StartRunner(start),
            })
            .await)
    }

    async fn started(&self, runtime: &DockerRuntime) -> Result<()> {
        let response = self.start(runtime).await?;
        ensure!(
            matches!(response, HelperResponse::Succeeded { .. }),
            "the runner did not start: {response:?}\n{}",
            log()
        );
        Ok(())
    }

    /// The agent's Cleanup of this runner's container.
    async fn clean(&self, runtime: &DockerRuntime) -> Result<()> {
        let id = docker(&["inspect", "-f", "{{.Id}}", &self.container()])?;
        let response = runtime
            .call(HelperRequest {
                environment_id: Some(self.environment),
                docker_socket: self.socket,
                prepared: Some(self.prepared()?),
                bootstrap: None,
                operation: AgentOperation::Cleanup {
                    expected_resource: LocalResourceIdentity::Docker {
                        object_id: UpstreamText::new(id)?,
                    },
                },
            })
            .await;
        ensure!(
            matches!(response, HelperResponse::Succeeded { .. }),
            "the Cleanup failed: {response:?}\n{}",
            log()
        );
        Ok(())
    }
}

/// Runs `docker` from `PATH`, answering what it printed.
fn docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker").args(args).output()?;
    ensure!(
        output.status.success(),
        "docker {args:?}: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

// ---------------------------------------------------------------------------------------------
// The agent's log
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

static LOG: OnceLock<Log> = OnceLock::new();

/// Collects this process's log. A rerun runs one test, so the log is that test's.
fn collect_log() {
    let writer = LOG.get_or_init(Log::default).clone();
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .try_init();
}

/// The log since [`clear_log`].
fn log() -> String {
    LOG.get().map_or_else(String::new, |log| {
        String::from_utf8_lossy(&log.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    })
}

fn clear_log() {
    if let Some(log) = LOG.get() {
        log.0.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

/// The lines that say a runner's work folder is on disk after all.
fn disk_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter(|line| {
            let line = line.to_ascii_lowercase();
            line.contains("work folder") && line.contains("on disk")
        })
        .map(str::to_owned)
        .collect()
}

/// Fails unless the log has exactly one line saying the work folder is on disk, naming `why`.
fn says_why(case: &str, why: &str) -> Result<()> {
    let log = log();
    let lines = disk_lines(&log);
    ensure!(
        lines.len() == 1 && lines[0].to_ascii_lowercase().contains(why),
        "{case}: expected one line with \"work folder\", \"on disk\" and {why:?}, got {lines:#?} in:\n{log}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Rerunning a test with another `docker`
// ---------------------------------------------------------------------------------------------

const RERUN: &str = "GRIDOPS_TEST_WORK_IN_MEMORY_DOCKER";

/// In the rerun, with `script` first on `PATH` as `docker`: its folder. In the test itself, reruns
/// it that way and answers `None`.
fn rerun(test: &str, script: &str) -> Result<Option<PathBuf>> {
    if let Some(directory) = std::env::var_os(RERUN) {
        collect_log();
        return Ok(Some(directory.into()));
    }
    let directory = tempfile::Builder::new()
        .prefix("gridops-work-docker-")
        .tempdir()?;
    write_script(directory.path(), script)?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture", "--include-ignored"])
        .env("PATH", first_on_path(directory.path())?)
        .env(RERUN, directory.path())
        .output()?;
    ensure!(
        output.status.success(),
        "{test} failed\n--- stdout\n{}\n--- stderr\n{}\n--- docker calls the stand-in could not answer\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        fs::read_to_string(directory.path().join("unsupported")).unwrap_or_default(),
    );
    Ok(None)
}

fn write_script(directory: &Path, script: &str) -> Result<()> {
    let path = directory.join("docker");
    fs::write(&path, script)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn first_on_path(directory: &Path) -> Result<String> {
    Ok(format!(
        "{}:{}",
        directory.display(),
        std::env::var("PATH")?
    ))
}

// ---------------------------------------------------------------------------------------------
// The stand-in `docker`
// ---------------------------------------------------------------------------------------------

/// A `docker` CLI whose state lives in files beside it. It knows containers (`create`, `run`,
/// `start`, `rm`, `inspect`, `ps`) and volumes (`volume create|inspect|ls|rm`), and answers as
/// Docker 29 does where the agent reads the answer. A container `run` detached stays running;
/// any other `run`, and every `exec`, succeeds and prints nothing.
///
/// - `calls`: one line per call. `creates/<n>`: the arguments of each runner's `create`,
///   NUL-separated.
/// - `fail`: one word, naming what fails: `volume-create`, `volume-inspect`, `create` (a runner's),
///   `create-volume` or `start-volume` (a runner's with a volume at its work folder), `read`
///   (`run`, `exec` and `cp`), or `mount-points` (an `exec` that makes folders).
/// - `hang-create`: while it exists, a runner's `create` with a volume never answers.
/// - `inspect-fails-once`: the next `inspect` of a runner's container fails as a daemon that does
///   not answer would (not "no such object"), and removes this file, so the one after answers.
/// - `df`: what `df -Pk` in a container prints; nothing without it.
/// - `barrier`: a runner's `start` waits (10 s at most) until that many were created.
const STAND_IN: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "${*//$'\n'/ }" >> "$d/calls"
mkdir -p "$d/containers" "$d/volumes" "$d/creates"
id=sha256:2f529cfa0d48433f3bd3f5c0723cb7bf34de2096d7dbec805c10f81048b19491
fails() { grep -qxF -- "$1" "$d/fail" 2>/dev/null; }
die() { echo "Error response from daemon: $*" >&2; exit 1; }
unsupported() { printf '%s\n' "$*" >> "$d/unsupported"; echo "stand-in docker: unsupported: $*" >&2; exit 2; }

# The folder of the container a name or id names.
container() {
  local c
  for c in "$d"/containers/*/; do
    [ -f "$c/id" ] || continue
    if [ "$(cat "$c/id")" = "$1" ] || [ "$(cat "$c/name")" = "${1#/}" ]; then echo "${c%/}"; return 0; fi
  done
  return 1
}

# Makes a container of `create`'s or `run`'s arguments, up to the image. Prints its folder.
new_container() {
  local c prev= a spec source kind field cid=
  cid=c0ffee$(printf '%05d%05d' "$RANDOM" "$RANDOM")
  c="$d/containers/$cid"; mkdir -p "$c"
  : > "$c/labels"; : > "$c/sources"; : > "$c/volumes"; : > "$c/name"; echo false > "$c/running"; echo 0 > "$c/exit"
  for a in "$@"; do
    case "$prev" in
      --name) echo "$a" > "$c/name" ;;
      --label|-l) echo "$a" >> "$c/labels" ;;
      -v|--volume)
        source=${a%%:*}
        case "$source" in
          /*) echo "$source" >> "$c/sources" ;;
          *) echo "$source" >> "$c/volumes"; echo "$d/volumes/$source/_data" >> "$c/sources" ;;
        esac ;;
      --mount)
        kind=; source=
        IFS=, read -ra spec <<< "$a"
        for field in "${spec[@]}"; do
          case "$field" in type=*) kind=${field#*=} ;; src=*|source=*) source=${field#*=} ;; esac
        done
        if [ "$kind" = volume ] && [ -n "$source" ]; then
          echo "$source" >> "$c/volumes"; echo "$d/volumes/$source/_data" >> "$c/sources"
        else echo "$source" >> "$c/sources"; fi ;;
    esac
    case "$a" in "$id"|registry.example/*) echo "$a" > "$c/image"; break ;; esac
    prev=$a
  done
  # Docker makes a volume that a container names and that does not exist, on disk.
  while IFS= read -r a; do [ -d "$d/volumes/$a" ] || { mkdir -p "$d/volumes/$a/_data"; : > "$d/volumes/$a/labels"; }; done < "$c/volumes"
  echo "$cid" > "$c/id"
  echo "$c"
}

create_cmd() {
  local c name= prev= a volume=false
  for a in "$@"; do [ "$prev" = --name ] && name=$a; case "$a" in *type=volume*) volume=true ;; esac; prev=$a; done
  [ -n "$name" ] && container "$name" > /dev/null && die "Conflict. The container name \"/$name\" is already in use"
  case "$name" in gridops-????????-????-????-????-????????????)
    printf '%s\0' create "$@" > "$d/creates/$(ls "$d/creates" | wc -l | tr -d ' ')"
    fails create && die "stand-in: no container"
    if $volume; then
      fails create-volume && die "stand-in: no container with a volume"
      [ -f "$d/hang-create" ] && exec sleep 30
    fi ;;
  esac
  c=$(new_container "$@")
  cat "$c/id"
}

run_cmd() {
  local c a detached=false
  fails read && die "stand-in: cannot run"
  for a in "$@"; do
    case "$a" in -d|--detach|-dit|-di) detached=true ;; "$id"|registry.example/*) break ;; esac
  done
  if $detached; then c=$(new_container "$@"); echo true > "$c/running"; cat "$c/id"; fi
  return 0
}

start_cmd() {
  local c ref= a waited=0 interactive=false
  for a in "$@"; do case "$a" in -i|--interactive|-ai) interactive=true ;; -*) ;; *) ref=$a ;; esac; done
  c=$(container "$ref") || die "No such container: $ref"
  if ! $interactive; then echo true > "$c/running"; echo "$ref"; return 0; fi
  IFS= read -r _
  if [ -f "$d/barrier" ]; then
    while [ "$(ls "$d/creates" | wc -l)" -lt "$(cat "$d/barrier")" ] && [ "$waited" -lt 100 ]; do sleep 0.1; waited=$((waited + 1)); done
  fi
  if fails start-volume && [ -s "$c/volumes" ]; then echo 128 > "$c/exit"; die "error while mounting volume: invalid argument"; fi
  echo true > "$c/running"
  exec sleep 30
}

template() { # template folder
  local t=$1 c=$2 sources= line running
  while IFS= read -r line; do sources+="$line"$'\n'; done < "$c/sources"
  running=$(cat "$c/running")
  t=${t//'{{range .Mounts}}{{.Source}}{{"\n"}}{{end}}'/"$sources"}
  t=${t//'{{.Id}}'/"$(cat "$c/id")"}
  t=${t//'{{.Name}}'/"/$(cat "$c/name")"}
  t=${t//'{{.Config.Image}}'/"$(cat "$c/image" 2>/dev/null)"}
  t=${t//'{{.Config.WorkingDir}}'//actions-runner}
  t=${t//'{{index .Config.Labels "io.gridops.fleet.environment"}}'/"$(sed -n 's/^io.gridops.fleet.environment=//p' "$c/labels")"}
  t=${t//'{{.State.Running}}'/"$running"}
  t=${t//'{{.State.Status}}'/"$([ "$running" = true ] && echo running || echo created)"}
  t=${t//'{{.State.ExitCode}}'/"$(cat "$c/exit")"}
  t=${t//'{{"\n"}}'/$'\n'}
  case "$t" in *'{{'*) unsupported "container template $1" ;; esac
  printf '%s\n' "$t"
}

inspect_cmd() {
  local format= ref c; local refs=()
  while [ $# -gt 0 ]; do
    case "$1" in -f|--format) format=$2; shift 2 ;; --format=*) format=${1#*=}; shift ;; -*) shift ;; *) refs+=("$1"); shift ;; esac
  done
  if [ -f "$d/inspect-fails-once" ]; then
    case "${refs[0]}" in gridops-????????-????-????-????-????????????)
      rm -f "$d/inspect-fails-once"; die "i/o timeout" ;;
    esac
  fi
  for ref in "${refs[@]}"; do
    c=$(container "$ref") || { echo "Error: No such object: $ref" >&2; exit 1; }
    if [ -n "$format" ]; then template "$format" "$c"; else echo "[{\"Id\":\"$(cat "$c/id")\"}]"; fi
  done
}

image_cmd() {
  [ "$1" = inspect ] || unsupported "image $*"
  case "$*" in *'{{.Id}}'*) echo "$id" ;; *) echo "[{\"Id\":\"$id\"}]" ;; esac
}

labelled() { # labels-file filter
  case "$2" in *=*) grep -qxF -- "$2" "$1" ;; *) grep -q -- "^$2=" "$1" || grep -qxF -- "$2" "$1" ;; esac
}

print_as() { # format labels-file name id quiet-prints
  local t=$1 key
  if [ -z "$t" ]; then echo "$5"; return; fi
  while [[ $t =~ \{\{\ ?\.Label\ \"([^\"]+)\"\ ?\}\} ]]; do
    key=${BASH_REMATCH[1]}
    t=${t//"${BASH_REMATCH[0]}"/"$(grep -F -- "$key=" "$2" | head -n 1 | sed "s|^$key=||")"}
  done
  t=${t//'{{.Name}}'/"$3"}; t=${t//'{{.Names}}'/"$3"}; t=${t//'{{.ID}}'/"$4"}
  t=${t//'\t'/$'\t'}
  case "$t" in *'{{'*) unsupported "list format $1" ;; esac
  printf '%s\n' "$t"
}

ps_cmd() {
  local all=false format= c ok f; local filters=()
  while [ $# -gt 0 ]; do
    case "$1" in
      -a|--all) all=true; shift ;; -aq|-qa) all=true; shift ;; -q|--quiet|--no-trunc) shift ;;
      --filter|-f) filters+=("$2"); shift 2 ;; --filter=*) filters+=("${1#*=}"); shift ;;
      --format) format=$2; shift 2 ;; --format=*) format=${1#*=}; shift ;;
      *) unsupported "ps $*" ;;
    esac
  done
  for c in "$d"/containers/*/; do
    [ -f "$c/id" ] || continue
    c=${c%/}
    $all || [ "$(cat "$c/running")" = true ] || continue
    ok=true
    for f in "${filters[@]}"; do
      case "$f" in
        label=*) labelled "$c/labels" "${f#label=}" || ok=false ;;
        volume=*) grep -qxF -- "${f#volume=}" "$c/volumes" || ok=false ;;
        name=*) grep -q -- "$(printf '%s' "${f#name=}" | sed 's|^^/\{0,1\}|^|')" "$c/name" || ok=false ;;
        *) unsupported "ps filter $f" ;;
      esac
    done
    $ok && print_as "$format" "$c/labels" "$(cat "$c/name")" "$(cat "$c/id")" "$(cat "$c/id")"
  done
  return 0
}

volume_cmd() {
  local sub=$1 name= format= v f ok c; shift
  local labels=() filters=() options=() names=()
  while [ $# -gt 0 ]; do
    case "$1" in
      --driver|-d) options+=("driver=$2"); shift 2 ;; --driver=*) options+=("driver=${1#*=}"); shift ;;
      --opt|-o) options+=("$2"); shift 2 ;; --opt=*) options+=("${1#*=}"); shift ;;
      --label) labels+=("$2"); shift 2 ;; --label=*) labels+=("${1#*=}"); shift ;;
      --name) names+=("$2"); shift 2 ;;
      -f|--format|--filter)
        if [ "$1" = -f ] && { [ "$sub" = rm ] || [ "$sub" = prune ]; }; then shift; continue; fi
        if [ "$1" = --filter ] || { [ "$1" = -f ] && [ "$sub" = ls ]; }; then filters+=("$2"); else format=$2; fi
        shift 2 ;;
      --filter=*) filters+=("${1#*=}"); shift ;; --format=*) format=${1#*=}; shift ;;
      -q|--quiet|--force) shift ;;
      -*) unsupported "volume $sub $*" ;;
      *) names+=("$1"); shift ;;
    esac
  done
  case "$sub" in
    create)
      fails volume-create && die "stand-in: no volume"
      name=${names[0]}; v="$d/volumes/$name"
      mkdir -p "$v/_data"; printf '%s\n' "${labels[@]}" > "$v/labels"; printf '%s\n' "${options[@]}" > "$v/options"
      echo "$name" ;;
    inspect)
      fails volume-inspect && die "stand-in: no answer"
      for name in "${names[@]}"; do
        v="$d/volumes/$name"
        [ -d "$v" ] || die "get $name: no such volume"
        if [ -z "$format" ]; then echo "[{\"Name\":\"$name\",\"Mountpoint\":\"$v/_data\"}]"; continue; fi
        f=${format//'{{.Mountpoint}}'/"$v/_data"}; f=${f//'{{ .Mountpoint }}'/"$v/_data"}
        print_as "$f" "$v/labels" "$name" "$name" "$name"
      done ;;
    ls|list)
      for v in "$d"/volumes/*/; do
        [ -d "$v" ] || continue
        v=${v%/}; ok=true
        for f in "${filters[@]}"; do
          case "$f" in
            label=*) labelled "$v/labels" "${f#label=}" || ok=false ;;
            name=*) case "$(basename "$v")" in *"${f#name=}"*) ;; *) ok=false ;; esac ;;
            dangling=true) grep -qsxF -- "$(basename "$v")" "$d"/containers/*/volumes && ok=false ;;
            *) unsupported "volume filter $f" ;;
          esac
        done
        $ok && print_as "$format" "$v/labels" "$(basename "$v")" "" "$(basename "$v")"
      done ;;
    rm|remove)
      for name in "${names[@]}"; do
        [ -d "$d/volumes/$name" ] || die "get $name: no such volume"
        for c in "$d"/containers/*/; do
          [ -f "$c/volumes" ] && grep -qxF -- "$name" "$c/volumes" && die "remove $name: volume is in use - [$(cat "$c/id")]"
        done
        rm -rf "$d/volumes/$name"; echo "$name"
      done ;;
    prune) ;;
    *) unsupported "volume $sub" ;;
  esac
  return 0
}

rm_cmd() {
  local a c
  for a in "$@"; do
    case "$a" in -*) continue ;; esac
    c=$(container "$a") && rm -rf "$c" && echo "$a"
  done
  return 0
}

cmd=$1; shift
[ "$cmd" = container ] && { cmd=$1; shift; }
case "$cmd" in
  version) echo linux/amd64 ;;
  info) echo stand-in-engine ;;
  image) image_cmd "$@" ;;
  inspect) inspect_cmd "$@" ;;
  create) create_cmd "$@" ;;
  run) run_cmd "$@" ;;
  start) start_cmd "$@" ;;
  exec) fails read && die "stand-in: cannot exec"
    case "$*" in
      *'mkdir -p "$folder"'*) fails mount-points && die "stand-in: cannot make a folder" ;;
      *' df -Pk '*) cat "$d/df" 2>/dev/null ;;
    esac
    exit 0 ;;
  cp) fails read && die "stand-in: cannot copy"; die "Could not find the file in container" ;;
  stop|kill|wait) ;;
  logs) cat "$d/marker" ;;
  ps) ps_cmd "$@" ;;
  rm) rm_cmd "$@" ;;
  volume) volume_cmd "$@" ;;
  *) unsupported "$cmd $*" ;;
esac
"#;

/// The stand-in's state, and a runner's state folder beside it.
struct StandIn {
    directory: PathBuf,
}

impl StandIn {
    /// With no container, volume, failure or runner folder; the image's externals cache is there.
    fn fresh(directory: &Path) -> Result<Self> {
        for state in ["containers", "volumes", "creates", "state"] {
            let _ = fs::remove_dir_all(directory.join(state));
        }
        for state in [
            "calls",
            "fail",
            "hang-create",
            "barrier",
            "inspect-fails-once",
            "df",
        ] {
            let _ = fs::remove_file(directory.join(state));
        }
        fs::write(directory.join("marker"), format!("{GITLAB_READY_MARKER}\n"))?;
        let stand_in = Self {
            directory: directory.to_path_buf(),
        };
        fs::create_dir_all(stand_in.root().join("externals").join(IMAGE_HEX))?;
        clear_log();
        Ok(stand_in)
    }

    fn root(&self) -> PathBuf {
        self.directory.join("state")
    }

    fn work(&self, runner: &Runner) -> PathBuf {
        self.root()
            .join("work")
            .join(runner.environment.to_string())
    }

    /// The folder a runner that shares the socket runs from, at the same path on the host.
    fn runner_root(&self, runner: &Runner) -> PathBuf {
        self.root()
            .join("runners")
            .join(runner.environment.to_string())
    }

    fn set(&self, file: &str, content: &str) -> Result<()> {
        Ok(fs::write(self.directory.join(file), content)?)
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.directory.join("calls")).unwrap_or_default()
    }

    /// The runtime with the setting (when given), on this test's state folder, with memory to spare.
    fn runtime(&self, setting: Option<&str>) -> DockerRuntime {
        let runtime = DockerRuntime::new(None, Some(SOCKET.to_owned()))
            .with_shared_roots(&self.root())
            .with_available_memory(|| Some(PLENTY_MIB));
        match setting {
            Some(setting) => runtime.with_work_in_memory(setting),
            None => runtime,
        }
    }

    fn volumes(&self) -> Result<Vec<String>> {
        entries(&self.directory.join("volumes"))
    }

    /// The arguments of every runner's `docker create`, in order.
    fn creates(&self) -> Result<Vec<Vec<String>>> {
        let mut creates = Vec::new();
        while let Ok(bytes) = fs::read(
            self.directory
                .join("creates")
                .join(creates.len().to_string()),
        ) {
            let text = String::from_utf8(bytes)?;
            creates.push(
                text.strip_suffix('\0')
                    .context("NUL-terminated arguments")?
                    .split('\0')
                    .map(str::to_owned)
                    .collect(),
            );
        }
        Ok(creates)
    }

    /// The arguments of the last `docker create` of `runner`.
    fn created(&self, runner: &Runner) -> Result<Vec<String>> {
        self.creates()?
            .into_iter()
            .rev()
            .find(|args| args.contains(&runner.container()))
            .context("no runner container was created")
    }

    /// Whether `runner`'s container has its work folder in memory. Fails when the folder on the
    /// host, the volumes and the container do not agree on it.
    fn in_memory(&self, runner: &Runner) -> Result<bool> {
        let args = self.created(runner)?;
        let work = self.work(runner);
        let volume = work_mount(&args, &work)?;
        let bind = pairs(&args, "-v")
            .iter()
            .any(|value| *value == format!("{0}:{0}", work.display()));
        let own: Vec<String> = self
            .volumes()?
            .into_iter()
            .filter(|name| name.contains(&runner.environment.to_string()))
            .collect();
        let kind = fs::symlink_metadata(&work)
            .context("the work folder is missing")?
            .file_type();
        if let Some(volume) = volume {
            ensure!(!bind, "the work folder is mounted twice: {args:?}");
            ensure!(own == [volume.clone()], "one volume per runner: {own:?}");
            ensure!(
                kind.is_symlink()
                    && fs::read_link(&work)?
                        == self.directory.join("volumes").join(&volume).join("_data"),
                "{} is not a link to the volume's mountpoint",
                work.display()
            );
            Ok(true)
        } else {
            ensure!(bind, "the runner has no work folder: {args:?}");
            ensure!(own.is_empty(), "a volume nobody uses is left: {own:?}");
            ensure!(kind.is_dir(), "{} is not a folder", work.display());
            Ok(false)
        }
    }

    /// Fails when anything of `runner` is left: a container, a volume, or its work folder or link.
    fn nothing_left(&self, runner: &Runner, when: &str) -> Result<()> {
        let left = self.left(runner)?;
        ensure!(left.is_empty(), "{when}: left behind: {left:?}\n{}", log());
        Ok(())
    }

    fn left(&self, runner: &Runner) -> Result<Vec<String>> {
        let mut left: Vec<String> = self
            .volumes()?
            .into_iter()
            .filter(|name| name.contains(&runner.environment.to_string()))
            .map(|name| format!("volume {name}"))
            .collect();
        for container in entries(&self.directory.join("containers"))? {
            let folder = self.directory.join("containers").join(&container);
            left.push(format!(
                "container {} {}",
                fs::read_to_string(folder.join("name"))?.trim(),
                fs::read_to_string(folder.join("volumes"))?.trim()
            ));
        }
        if fs::symlink_metadata(self.work(runner)).is_ok() {
            left.push(self.work(runner).display().to_string());
        }
        Ok(left)
    }
}

/// The names in `folder`, sorted; none when it does not exist.
fn entries(folder: &Path) -> Result<Vec<String>> {
    let Ok(read) = fs::read_dir(folder) else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entry in read {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// The value after each `flag` in `args`.
fn pairs<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .collect()
}

/// The volume mounted at `work` with `--mount`, if one is. Fails unless it is a writable volume
/// into which Docker copies nothing of the image.
fn work_mount(args: &[String], work: &Path) -> Result<Option<String>> {
    let work = work.display().to_string();
    for mount in pairs(args, "--mount") {
        let fields: Vec<&str> = mount.split(',').collect();
        let field = |names: &[&str]| {
            fields.iter().find_map(|field| {
                let (key, value) = field.split_once('=')?;
                names.contains(&key).then(|| value.to_owned())
            })
        };
        if field(&["dst", "target", "destination"]).as_deref() != Some(&work) {
            continue;
        }
        ensure!(
            field(&["type"]).as_deref() == Some("volume")
                && fields.contains(&"volume-nocopy")
                && !fields.iter().any(|field| field.starts_with("readonly")),
            "not a writable volume with volume-nocopy: {mount}"
        );
        return field(&["src", "source"])
            .map(Some)
            .context("an unnamed volume at the work folder");
    }
    Ok(None)
}

// ---------------------------------------------------------------------------------------------
// Against the stand-in
// ---------------------------------------------------------------------------------------------

/// The arguments of `runner`'s `docker create` before #414, up to the command. Copied from
/// `create_args`, `shared_socket_args` and `start_gitlab` as they were.
fn arguments_before_414(runner: &Runner, root: &Path) -> Vec<String> {
    let environment = runner.environment;
    let mut args: Vec<String> = [
        "create",
        "-i",
        "--name",
        &format!("gridops-{environment}"),
        "--label",
        &format!("{LABEL}={environment}"),
        "--cpus",
        "2.000",
        "--memory",
        "5120m",
        "--pids-limit",
        "4096",
        "--cap-drop",
        "ALL",
        "--cap-add",
        "CHOWN",
        "--cap-add",
        "DAC_OVERRIDE",
        "--cap-add",
        "FOWNER",
        "--cap-add",
        "SETUID",
        "--cap-add",
        "SETGID",
        "--security-opt",
        "no-new-privileges:true",
        "--log-opt",
        "max-size=20m",
        "--entrypoint",
        "",
        "--init",
    ]
    .map(str::to_owned)
    .to_vec();
    if runner.gitlab {
        args.extend(["-v".to_owned(), format!("{SOCKET}:{SOCKET}")]);
        for variable in
            gridops_core::provisioning::gitlab_runner_env("https://gitlab.example.com", 600)
        {
            args.extend(["-e".to_owned(), variable]);
        }
        args.push(IMAGE.to_owned());
        return args;
    }
    if runner.socket {
        let work = root.join("work").join(environment.to_string());
        let runner_root = root.join("runners").join(environment.to_string());
        let externals = root.join("externals").join(IMAGE_HEX);
        let (work, runner_root, externals) = (
            work.display().to_string(),
            runner_root.display().to_string(),
            externals.display().to_string(),
        );
        for (flag, value) in [
            ("-v", format!("{SOCKET}:{SOCKET}")),
            ("-v", format!("{work}:{work}")),
            ("-v", format!("{runner_root}:{runner_root}")),
            (
                "--mount",
                format!("type=bind,source={externals},target={externals},readonly"),
            ),
            ("-e", format!("GRIDOPS_RUNNER_WORK={work}")),
            ("-e", format!("GRIDOPS_RUNNER_ROOT={runner_root}")),
            ("-e", format!("GRIDOPS_RUNNER_EXTERNALS={externals}")),
            ("-e", format!("RUNNER_TOOL_CACHE={work}/_tool")),
            ("-e", format!("AGENT_TOOLSDIRECTORY={work}/_tool")),
        ] {
            args.extend([flag.to_owned(), value]);
        }
    }
    args.extend(["-e".to_owned(), "RUNNER_ALLOW_RUNASROOT=1".to_owned()]);
    args.push(if runner.socket {
        format!("sha256:{IMAGE_HEX}")
    } else {
        IMAGE.to_owned()
    });
    args
}

/// Off, every runner's arguments are byte for byte today's, and no volume is ever made. On, a
/// GitHub runner that shares the socket differs in two places only, its script aside: its work
/// folder is a volume at the same path, and it gets no swap. A runner without the socket and a GitLab runner stay as
/// they are even when their pool is listed.
#[tokio::test]
async fn the_docker_arguments_change_only_for_a_listed_pools_runner_that_shares_the_socket()
-> Result<()> {
    let Some(directory) = rerun(
        "the_docker_arguments_change_only_for_a_listed_pools_runner_that_shares_the_socket",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let shared = Runner::named("merge-queue-1a2b3c4d")?;
    let alone = Runner {
        socket: false,
        ..Runner::named("merge-queue-1a2b3c4d")?
    };
    let gitlab = Runner {
        gitlab: true,
        material: json!({
            "kind": "gitlab_runner", "token": "fake-registration-token",
            "url": "https://gitlab.example.com", "wait_timeout_seconds": 600,
        })
        .to_string(),
        ..Runner::named("merge-queue-1a2b3c4d")?
    };

    let mut shared_off = Vec::new();
    for setting in [None, Some("merge-queue=2560")] {
        for (kind, runner) in [
            ("shared", &shared),
            ("no socket", &alone),
            ("GitLab", &gitlab),
        ] {
            let stand_in = StandIn::fresh(&directory)?;
            runner.started(&stand_in.runtime(setting)).await?;
            let args = stand_in.created(runner)?;
            if kind == "shared" && setting.is_some() {
                continue;
            }
            // The last three are the shell, its flag and the runner's script.
            let options = args.len().saturating_sub(3);
            assert_eq!(
                args[..options],
                arguments_before_414(runner, &stand_in.root())[..],
                "{kind}, setting {setting:?}: the arguments changed"
            );
            ensure!(
                !stand_in.calls().contains("volume create"),
                "{kind}, setting {setting:?}: a volume was made: {}",
                stand_in.calls()
            );
            if kind == "shared" {
                ensure!(!stand_in.in_memory(runner)?);
                shared_off = args;
            }
        }
    }

    let stand_in = StandIn::fresh(&directory)?;
    shared
        .started(&stand_in.runtime(Some("merge-queue=2560")))
        .await?;
    ensure!(stand_in.in_memory(&shared)?, "not in memory\n{}", log());
    let work = stand_in.work(&shared).display().to_string();
    let mut on = stand_in.created(&shared)?;
    let swap = on
        .iter()
        .position(|arg| arg == "--memory-swap")
        .context("a runner whose folder counts in its memory limit must get no swap")?;
    assert_eq!(on[swap + 1], "5120m", "swap is off when it equals --memory");
    on.drain(swap..swap + 2);
    let mut off = shared_off;
    let mount = on
        .windows(2)
        .position(|pair| pair[0] == "--mount" && pair[1].contains("type=volume"))
        .context("the volume")?;
    on.drain(mount..mount + 2);
    let bind = off
        .iter()
        .position(|arg| *arg == format!("{work}:{work}"))
        .context("the bind")?;
    off.drain(bind - 1..=bind);
    // Its script also records its memory peak (#418), which
    // `only_a_runner_with_its_folder_in_memory_records_its_memory_peak_as_it_exits` pins.
    on.pop().context("a script")?;
    off.pop().context("a script")?;
    assert_eq!(on, off, "something else changed");

    // The volume: memory, capped, and labelled so the sweep at agent start can tell whose it is.
    let volumes = stand_in.volumes()?;
    let folder = stand_in.directory.join("volumes").join(&volumes[0]);
    let options = fs::read_to_string(folder.join("options"))?;
    let options: Vec<&str> = options.lines().collect();
    ensure!(
        options.contains(&"type=tmpfs")
            && options.iter().any(|option| {
                option
                    .strip_prefix("o=")
                    .is_some_and(|o| o.split(',').any(|o| o == "size=2560m"))
            }),
        "not a tmpfs of 2560 MiB: {options:?}"
    );
    let labels = fs::read_to_string(folder.join("labels"))?;
    ensure!(
        labels.contains(&shared.environment.to_string()),
        "no label names the runner's environment: {labels:?}"
    );
    Ok(())
}

/// The runner's name is `<pool>-<8 lowercase hex>`; the pool is everything before that suffix, and
/// it must equal a listed pool. A name or a bootstrap that says no pool means the disk.
#[tokio::test]
async fn only_a_runner_whose_whole_pool_name_is_listed_gets_its_work_folder_in_memory() -> Result<()>
{
    let Some(directory) = rerun(
        "only_a_runner_whose_whole_pool_name_is_listed_gets_its_work_folder_in_memory",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let unreadable = json!({"kind": "github_jit", "jit_config": "not-a-jit-config"}).to_string();
    for (setting, name, material, memory) in [
        ("linux-x=2560", "linux-x-1a2b3c4d", None, true),
        ("linux-x=2560", "linux-1a2b3c4d", None, false),
        ("linux-x=2560", "linux-x-queue-1a2b3c4d", None, false),
        ("linux=2560", "linux-x-1a2b3c4d", None, false),
        ("linux-x-queue=2560", "linux-x-1a2b3c4d", None, false),
        (
            "linux=64,linux-x=2560,linux-x-queue=64",
            "linux-x-1a2b3c4d",
            None,
            true,
        ),
        // Not the suffix the server gives.
        ("linux-x=2560", "linux-x", None, false),
        ("linux-x=2560", "linux-x-1a2b3c4", None, false),
        ("linux-x=2560", "linux-x-1a2b3c4d5", None, false),
        ("linux-x=2560", "linux-x-1A2B3C4D", None, false),
        ("linux-x=2560", "linux-x1a2b3c4d", None, false),
        // One suffix is taken off, never two.
        ("linux-x=2560", "linux-x-1a2b3c4d-5e6f7a8b", None, false),
        ("linux-x=2560", "unreadable", Some(unreadable), false),
        // A persistent runner's registration names it in the clear.
        (
            "linux-x=2560",
            "linux-x-1a2b3c4d",
            Some(registration("linux-x-1a2b3c4d")),
            true,
        ),
        (
            "linux-x=2560",
            "linux-1a2b3c4d",
            Some(registration("linux-1a2b3c4d")),
            false,
        ),
    ] {
        let case = format!("{setting}, runner {name}");
        let stand_in = StandIn::fresh(&directory)?;
        let persistent = material
            .as_ref()
            .is_some_and(|material| material.contains("github_registration"));
        let mut runner = Runner::named(name)?;
        if persistent {
            runner.mode = RunnerMode::Persistent;
        }
        if let Some(material) = material {
            runner.material = material;
        }
        runner.started(&stand_in.runtime(Some(setting))).await?;
        assert_eq!(stand_in.in_memory(&runner)?, memory, "{case}\n{}", log());
        if memory {
            assert_eq!(disk_lines(&log()), Vec::<String>::new(), "{case}");
            if setting.contains(',') {
                ensure!(
                    stand_in.calls().contains("size=2560m"),
                    "{case}: another pool's cap"
                );
            }
        } else {
            says_why(&case, "")?;
        }
    }
    Ok(())
}

/// One obstacle, or none.
struct Case {
    what: &'static str,
    cap: u64,
    tmp: Option<u64>,
    available: Option<u64>,
    fail: &'static str,
    /// What the line must name; `None` when the folder is in memory after all.
    why: Option<&'static str>,
}

/// Whatever keeps the folder out of memory, the runner runs with today's folder on disk, nothing
/// half-made is left, and one line says why.
#[tokio::test]
async fn every_obstacle_leads_to_the_disk_a_running_runner_and_one_line_saying_why() -> Result<()> {
    let Some(directory) = rerun(
        "every_obstacle_leads_to_the_disk_a_running_runner_and_one_line_saying_why",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let exactly = LIMIT_MIB + RESERVE_MIB;
    let fits = LIMIT_MIB - PROCESSES_MIB;
    let case = |what, cap, tmp, available, fail, why| Case {
        what,
        cap,
        tmp,
        available,
        fail,
        why,
    };
    for case in [
        case("the largest cap", fits, None, Some(PLENTY_MIB), "", None),
        case(
            "a cap 1 MiB larger",
            fits + 1,
            None,
            Some(PLENTY_MIB),
            "",
            Some("memory limit"),
        ),
        case(
            "the largest cap with /tmp",
            fits - 1024,
            Some(1024),
            Some(PLENTY_MIB),
            "",
            None,
        ),
        case(
            "1 MiB larger with /tmp",
            fits - 1023,
            Some(1024),
            Some(PLENTY_MIB),
            "",
            Some("memory limit"),
        ),
        case(
            "a cap over the limit",
            LIMIT_MIB * 2,
            None,
            Some(PLENTY_MIB),
            "",
            Some("memory limit"),
        ),
        case("just enough memory", CAP_MIB, None, Some(exactly), "", None),
        case(
            "1 MiB too little memory",
            CAP_MIB,
            None,
            Some(exactly - 1),
            "",
            Some("available"),
        ),
        case("memory unknown", CAP_MIB, None, None, "", Some("available")),
        case(
            "no volume",
            CAP_MIB,
            None,
            Some(PLENTY_MIB),
            "volume-create",
            Some("volume"),
        ),
        case(
            "no mountpoint",
            CAP_MIB,
            None,
            Some(PLENTY_MIB),
            "volume-inspect",
            Some("mountpoint"),
        ),
        case(
            "link taken",
            CAP_MIB,
            None,
            Some(PLENTY_MIB),
            "taken",
            Some("link"),
        ),
        case(
            "no container with it",
            CAP_MIB,
            None,
            Some(PLENTY_MIB),
            "create-volume",
            Some("create"),
        ),
        case(
            "it does not mount",
            CAP_MIB,
            None,
            Some(PLENTY_MIB),
            "start-volume",
            Some("start"),
        ),
    ] {
        let stand_in = StandIn::fresh(&directory)?;
        let runner = Runner {
            tmp_mib: case.tmp,
            ..Runner::named("merge-queue-1a2b3c4d")?
        };
        let kept = stand_in.work(&runner).join("kept");
        if case.fail == "taken" {
            fs::create_dir_all(stand_in.work(&runner))?;
            fs::write(&kept, "not the agent's to remove")?;
        }
        stand_in.set("fail", case.fail)?;
        let available = case.available;
        let runtime = stand_in
            .runtime(Some(&format!("merge-queue={}", case.cap)))
            .with_available_memory(move || available);
        runner
            .started(&runtime)
            .await
            .with_context(|| case.what.to_owned())?;
        assert_eq!(
            stand_in.in_memory(&runner).context(case.what)?,
            case.why.is_none(),
            "{}\n{}",
            case.what,
            log()
        );
        if let Some(why) = case.why {
            says_why(case.what, why)?;
            let args = stand_in.created(&runner)?;
            ensure!(
                !args.iter().any(|arg| arg == "--memory-swap"),
                "{}: a runner on disk keeps its swap: {args:?}",
                case.what
            );
        }
        if case.fail == "taken" {
            ensure!(kept.is_file(), "the agent removed what was there before");
        }
        // One container for the runner, whichever way it went.
        let runners = docker(&["ps", "-a", "-q", "--filter", &format!("label={LABEL}")])?;
        assert_eq!(runners.lines().count(), 1, "{}: {runners}", case.what);
    }

    // A refused entry turns off its own pool, and only that one.
    let setting = "typo=lots,zero=0,twice=2560,twice=1024,merge-queue=2560";
    for (pool, memory) in [
        ("typo", false),
        ("zero", false),
        ("twice", false),
        ("merge-queue", true),
    ] {
        let stand_in = StandIn::fresh(&directory)?;
        let runtime = stand_in.runtime(Some(setting));
        clear_log();
        let runner = Runner::named(&format!("{pool}-1a2b3c4d"))?;
        runner.started(&runtime).await?;
        assert_eq!(stand_in.in_memory(&runner)?, memory, "{pool}\n{}", log());
        if !memory {
            says_why(pool, pool)?;
        }
    }

    // With the setting missing or empty, the agent says nothing of a feature nobody asked for.
    for setting in [None, Some(""), Some("  ")] {
        let stand_in = StandIn::fresh(&directory)?;
        let runner = Runner::named("merge-queue-1a2b3c4d")?;
        runner.started(&stand_in.runtime(setting)).await?;
        ensure!(!stand_in.in_memory(&runner)?);
        let loud: Vec<String> = log()
            .lines()
            .filter(|line| {
                line.contains("WARN") || line.contains("ERROR") || line.contains(SETTING)
            })
            .map(str::to_owned)
            .collect();
        ensure!(loud.is_empty(), "setting {setting:?}: {loud:#?}");
    }
    Ok(())
}

/// Memory is read before a runner uses it. So a runner's whole limit is held back from the check
/// until its container has started: two that start together never both count on the same memory.
/// It is given back then, and when the Start fails.
#[tokio::test]
async fn two_runners_starting_together_never_both_count_on_the_same_memory() -> Result<()> {
    let Some(directory) = rerun(
        "two_runners_starting_together_never_both_count_on_the_same_memory",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let stand_in = StandIn::fresh(&directory)?;
    // Enough for one, and 1 MiB short of two.
    let available = Arc::new(AtomicU64::new(LIMIT_MIB * 2 + RESERVE_MIB - 1));
    let reading = Arc::clone(&available);
    let runtime = stand_in
        .runtime(Some("merge-queue=2560"))
        .with_available_memory(move || Some(reading.load(Ordering::SeqCst)));
    // Neither starts before both are created, so both were checked while none had started.
    stand_in.set("barrier", "2")?;
    let first = Runner::named("merge-queue-1a2b3c4d")?;
    let second = Runner::named("merge-queue-5e6f7a8b")?;
    let (one, two) = tokio::join!(first.started(&runtime), second.started(&runtime));
    one?;
    two?;
    let memory = [stand_in.in_memory(&first)?, stand_in.in_memory(&second)?];
    assert_eq!(
        memory.iter().filter(|memory| **memory).count(),
        1,
        "exactly one of the two may be in memory: {memory:?}\n{}",
        log()
    );
    says_why("the other", "available")?;

    // Both have started, so the next one is checked against the reading alone.
    let third = Runner::named("merge-queue-9c0d1e2f")?;
    third.started(&runtime).await?;
    ensure!(
        stand_in.in_memory(&third)?,
        "the hold outlived the Start\n{}",
        log()
    );

    // A Start that fails gives its hold back.
    stand_in.set("fail", "create")?;
    let failed = Runner::named("merge-queue-aabbccdd")?;
    let response = failed.start(&runtime).await?;
    ensure!(
        matches!(response, HelperResponse::Failed { .. }),
        "{response:?}"
    );
    stand_in.set("fail", "")?;
    let last = Runner::named("merge-queue-00112233")?;
    last.started(&runtime).await?;
    ensure!(
        stand_in.in_memory(&last)?,
        "a failed Start kept its hold\n{}",
        log()
    );
    Ok(())
}

/// A Start that fails on disk too, and one the agent drops part way, leave no volume, no link and
/// no container.
#[tokio::test]
async fn a_failed_or_dropped_start_leaves_no_volume_and_no_link() -> Result<()> {
    let Some(directory) = rerun(
        "a_failed_or_dropped_start_leaves_no_volume_and_no_link",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let stand_in = StandIn::fresh(&directory)?;
    let runtime = stand_in.runtime(Some("merge-queue=2560"));
    stand_in.set("fail", "create")?;
    let failed = Runner::named("merge-queue-1a2b3c4d")?;
    let response = failed.start(&runtime).await?;
    ensure!(
        matches!(response, HelperResponse::Failed { .. }),
        "{response:?}"
    );
    ensure!(
        stand_in.calls().contains("volume create"),
        "the folder was never in memory, so this shows nothing: {}",
        stand_in.calls()
    );
    stand_in.nothing_left(&failed, "after a failed Start")?;

    let stand_in = StandIn::fresh(&directory)?;
    stand_in.set("hang-create", "")?;
    let dropped = Runner::named("merge-queue-1a2b3c4d")?;
    {
        let start = dropped.start(&runtime);
        tokio::pin!(start);
        let deadline = Instant::now() + Duration::from_secs(20);
        while stand_in.creates()?.is_empty() {
            ensure!(Instant::now() < deadline, "no create: {}", stand_in.calls());
            tokio::select! {
                response = &mut start => bail!("the Start ended: {:?}", response?),
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
        ensure!(!stand_in.volumes()?.is_empty(), "no volume to leave behind");
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while !stand_in.left(&dropped)?.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stand_in.nothing_left(&dropped, "after a dropped Start")
}

/// Cleanup needs neither the setting (it may have been turned off since) nor an answer about what
/// is in the folder: it removes the volume and the link either way, and succeeds.
#[tokio::test]
async fn cleanup_removes_the_folder_in_memory_even_when_nothing_can_be_read_from_it() -> Result<()>
{
    let Some(directory) = rerun(
        "cleanup_removes_the_folder_in_memory_even_when_nothing_can_be_read_from_it",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    for fail in ["", "read"] {
        let stand_in = StandIn::fresh(&directory)?;
        let cache = RunnerCache::new(stand_in.root(), BYTES_PER_GB).with_go_prefetch(true);
        let runtime = stand_in
            .runtime(Some("merge-queue=2560"))
            .with_runner_cache(cache.clone());
        let runner = Runner::named("merge-queue-1a2b3c4d")?;
        runner.started(&runtime).await?;
        ensure!(stand_in.in_memory(&runner)?, "not in memory\n{}", log());
        stand_in.set("fail", fail)?;
        runner
            .clean(&stand_in.runtime(None).with_runner_cache(cache))
            .await?;
        stand_in.nothing_left(&runner, &format!("Cleanup, failing {fail:?}"))?;
    }
    Ok(())
}

/// With a runner cache, the tool cache's mount points are made in the volume. Where they cannot
/// be, the folder is on disk, where the cache works as before.
#[tokio::test]
async fn a_tool_cache_that_cannot_be_prepared_in_memory_puts_the_folder_on_disk() -> Result<()> {
    let Some(directory) = rerun(
        "a_tool_cache_that_cannot_be_prepared_in_memory_puts_the_folder_on_disk",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let stand_in = StandIn::fresh(&directory)?;
    let runtime = stand_in
        .runtime(Some("merge-queue=2560"))
        .with_runner_cache(RunnerCache::new(stand_in.root(), BYTES_PER_GB));
    stand_in.set("fail", "mount-points")?;
    let runner = Runner::named("merge-queue-1a2b3c4d")?;
    runner.started(&runtime).await?;
    ensure!(
        stand_in.calls().contains("volume create"),
        "the folder was never in memory, so this shows nothing: {}",
        stand_in.calls()
    );
    ensure!(!stand_in.in_memory(&runner)?, "in memory\n{}", log());
    says_why("no mount points", "mount points")?;
    ensure!(
        stand_in.work(&runner).join("_tool").is_dir(),
        "the tool cache was not set up on disk"
    );
    Ok(())
}

/// A runner container that something else removed leaves a folder that still holds memory. Its
/// Cleanup removes it, and so does the recovery of a Start an agent restart cut short.
#[tokio::test]
async fn a_folder_in_memory_goes_with_a_runner_container_that_is_already_gone() -> Result<()> {
    let Some(directory) = rerun(
        "a_folder_in_memory_goes_with_a_runner_container_that_is_already_gone",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    for recovery in [false, true] {
        let stand_in = StandIn::fresh(&directory)?;
        let runtime = stand_in.runtime(Some("merge-queue=2560"));
        let runner = Runner::named("merge-queue-1a2b3c4d")?;
        runner.started(&runtime).await?;
        ensure!(stand_in.in_memory(&runner)?, "not in memory\n{}", log());
        let id = docker(&["inspect", "-f", "{{.Id}}", &runner.container()])?;
        docker(&["rm", "-f", &id])?;
        let request = |operation| -> Result<HelperRequest> {
            Ok(HelperRequest {
                environment_id: Some(runner.environment),
                docker_socket: true,
                prepared: Some(runner.prepared()?),
                bootstrap: None,
                operation,
            })
        };
        if recovery {
            let remains = runtime
                .interrupted_start(request(AgentOperation::CleanupPlacement)?, false)
                .await;
            ensure!(matches!(remains, StartRemains::Nothing), "{remains:?}");
        } else {
            let response = runtime
                .call(request(AgentOperation::Cleanup {
                    expected_resource: LocalResourceIdentity::Docker {
                        object_id: UpstreamText::new(id)?,
                    },
                })?)
                .await;
            ensure!(
                matches!(response, HelperResponse::Succeeded { .. }),
                "{response:?}"
            );
        }
        stand_in.nothing_left(&runner, &format!("container gone, recovery {recovery}"))?;
    }
    Ok(())
}

/// Docker will not remove a volume that a container the job left behind still mounts. Cleanup
/// succeeds all the same, says so, and removes the link; the next agent start removes the volume.
#[tokio::test]
async fn a_volume_still_in_use_does_not_fail_cleanup_and_goes_at_the_next_start() -> Result<()> {
    let Some(directory) = rerun(
        "a_volume_still_in_use_does_not_fail_cleanup_and_goes_at_the_next_start",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let stand_in = StandIn::fresh(&directory)?;
    let runtime = stand_in.runtime(Some("merge-queue=2560"));
    let runner = Runner::named("merge-queue-1a2b3c4d")?;
    runner.started(&runtime).await?;
    ensure!(stand_in.in_memory(&runner)?, "not in memory\n{}", log());
    let volume = stand_in.volumes()?.remove(0);
    let left_by_the_job = docker(&[
        "run",
        "--detach",
        "--mount",
        &format!("type=volume,src={volume},dst=/there"),
        IMAGE,
    ])?;
    clear_log();
    runner.clean(&runtime).await?;
    ensure!(
        fs::symlink_metadata(stand_in.work(&runner)).is_err(),
        "the link stayed"
    );
    ensure!(
        log()
            .lines()
            .any(|line| line.contains("WARN") && line.contains(&volume)),
        "nothing said the volume stayed:\n{}",
        log()
    );

    docker(&["rm", "-f", &left_by_the_job])?;
    stand_in.runtime(None).sweep_work_in_memory().await;
    stand_in.nothing_left(&runner, "after the next start's sweep")
}

/// A Start sent again for a runner that is live answers with its container, and leaves its folder
/// in memory, its holder and its link as they are.
#[tokio::test]
async fn a_second_start_of_a_live_runner_leaves_its_folder_in_memory_alone() -> Result<()> {
    let Some(directory) = rerun(
        "a_second_start_of_a_live_runner_leaves_its_folder_in_memory_alone",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let stand_in = StandIn::fresh(&directory)?;
    let runtime = stand_in.runtime(Some("merge-queue=2560"));
    let runner = Runner::named("merge-queue-1a2b3c4d")?;
    runner.started(&runtime).await?;
    ensure!(stand_in.in_memory(&runner)?, "not in memory\n{}", log());
    // The containers by id, so one that was removed and made again shows.
    let containers = || entries(&directory.join("containers"));
    let before = (containers()?, stand_in.left(&runner)?);
    runner.started(&runtime).await?;
    let after = (containers()?, stand_in.left(&runner)?);
    ensure!(
        after == before,
        "the second Start changed {before:?} into {after:?}\n{}",
        log()
    );
    ensure!(stand_in.in_memory(&runner)?, "not in memory\n{}", log());
    Ok(())
}

/// A Start sent again for a live runner whose first look for its container fails once (Docker
/// answers, but not "no such object", then recovers) goes on as if the runner were new. What that
/// attempt then fails at, it removes only what it made itself: the live runner's container,
/// holder, volume, link and shared folders stay as they are, with the folder in memory and on disk.
#[tokio::test]
async fn a_repeated_start_whose_first_look_fails_leaves_the_live_runners_folders_alone()
-> Result<()> {
    let Some(directory) = rerun(
        "a_repeated_start_whose_first_look_fails_leaves_the_live_runners_folders_alone",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    for setting in [Some("merge-queue=2560"), None] {
        let stand_in = StandIn::fresh(&directory)?;
        let runtime = stand_in.runtime(setting);
        let runner = Runner::named("merge-queue-1a2b3c4d")?;
        runner.started(&runtime).await?;
        ensure!(
            stand_in.in_memory(&runner)? == setting.is_some(),
            "{setting:?}: not where it should be\n{}",
            log()
        );
        // What the live job has written: in its work folder (through the link when it is in
        // memory) and in its runner root.
        let work = stand_in.work(&runner);
        let runner_root = stand_in
            .root()
            .join("runners")
            .join(runner.environment.to_string());
        fs::write(work.join("checkout"), "the job's files")?;
        fs::write(runner_root.join(".runner"), "the runner's files")?;
        // The containers by id, so one that was removed and made again shows.
        let containers = || entries(&directory.join("containers"));
        let before = (containers()?, stand_in.left(&runner)?);
        let calls_before = stand_in.calls().len();
        stand_in.set("inspect-fails-once", "")?;
        let _ = runner.start(&runtime).await?;
        let calls = stand_in.calls();
        let calls = &calls[calls_before..];
        ensure!(
            !stand_in.directory.join("inspect-fails-once").exists(),
            "{setting:?}: the Start never looked for its container, so this shows nothing: {calls}"
        );
        let after = (containers()?, stand_in.left(&runner)?);
        ensure!(
            after == before,
            "{setting:?}: the repeated Start changed {before:?} into {after:?}\n{calls}\n{}",
            log()
        );
        ensure!(
            fs::read_to_string(work.join("checkout")).is_ok()
                && fs::read_to_string(runner_root.join(".runner")).is_ok()
                && !calls.contains("-mindepth 1 -delete"),
            "{setting:?}: the repeated Start emptied a folder of the live runner\n{calls}\n{}",
            log()
        );
        ensure!(
            stand_in.in_memory(&runner)? == setting.is_some(),
            "{setting:?}: no longer where it was\n{}",
            log()
        );
    }
    Ok(())
}

/// Why the agent binary must not run here, if it must not. It takes no other shared work root than
/// the host's, and its sweep would take a link there for a leftover of its own and remove it. In a
/// container, as a CI job on a socket-sharing runner is, that folder holds the runner's own mounts
/// and no host agent writes to it.
fn a_host_agent_may_be_here() -> Option<&'static str> {
    let state = Path::new("/var/lib/gridops-agent");
    fs::read_dir(state).ok()?;
    if !Path::new("/.dockerenv").exists() {
        return Some("this user can read a host agent's state folder, /var/lib/gridops-agent");
    }
    fs::read_dir(state.join("work"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
        .then_some("/var/lib/gridops-agent/work holds a link, which the sweep could remove")
}

/// `gridops-host-agent run` reads the setting, names each refused entry once, goes on, and sweeps
/// the volumes a crash left, with the setting or without it.
#[test]
fn the_agent_reads_the_setting_names_each_refused_entry_once_and_sweeps_at_start() -> Result<()> {
    if let Some(why) = a_host_agent_may_be_here() {
        // Written past libtest's capture, so that a skip is seen.
        writeln!(
            std::io::stderr(),
            "SKIPPED the_agent_reads_the_setting_names_each_refused_entry_once_and_sweeps_at_start: {why}"
        )?;
        return Ok(());
    }
    let directory = tempfile::Builder::new()
        .prefix("gridops-work-docker-")
        .tempdir()?;
    write_script(directory.path(), STAND_IN)?;
    let run = |setting: Option<&str>| -> Result<(String, String)> {
        let _ = fs::remove_file(directory.path().join("calls"));
        let mut agent = Command::new(env!("CARGO_BIN_EXE_gridops-host-agent"));
        agent
            .arg("run")
            // Nothing of the caller's own agent settings or log filter.
            .env_clear()
            .env("PATH", first_on_path(directory.path())?)
            .env("GRIDOPS_FLEET_URL", "http://127.0.0.1:9")
            .env("GRIDOPS_AGENT_STATE_DIR", directory.path().join("agent"))
            .env("GRIDOPS_AGENT_DOCKER_SOCKET", SOCKET);
        if let Some(setting) = setting {
            agent.env(SETTING, setting);
        }
        // This machine is not enrolled, so the agent stops once it has set itself up.
        let output = agent.output()?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        ensure!(
            stderr.contains("isn't enrolled yet"),
            "the agent did not get as far as its session: {stderr}"
        );
        let calls = fs::read_to_string(directory.path().join("calls")).unwrap_or_default();
        Ok((stderr, calls))
    };

    let refused = ["typo=lots", "zero=0", "no-cap", "Bad_Name=2560", "minus=-1"];
    let (stderr, calls) = run(Some(&format!(
        "{},twice=2560,twice=1024,merge-queue=2560",
        refused.join(",")
    )))?;
    for entry in refused.into_iter().chain(["twice"]) {
        let lines: Vec<&str> = stderr
            .lines()
            .filter(|line| line.contains(SETTING) && line.contains(entry))
            .collect();
        ensure!(
            lines.len() == 1,
            "expected one line with {SETTING} and {entry:?}, got {lines:#?} in:\n{stderr}"
        );
    }
    ensure!(calls.contains("volume ls"), "no sweep: {calls:?}");

    let (stderr, calls) = run(None)?;
    ensure!(!stderr.contains(SETTING), "nobody asked for it: {stderr}");
    ensure!(
        calls.contains("volume ls"),
        "no sweep once the setting is gone: {calls:?}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The peak of a job's memory (#418), against the stand-in
// ---------------------------------------------------------------------------------------------

/// Where a runner whose work folder is in memory leaves its container's memory peak, in its root.
const PEAK_FILE: &str = ".gridops-memory-peak";
/// Far more than a Cleanup against the stand-in takes.
const PATIENCE: Duration = Duration::from_secs(20);

/// What Cleanup finds at [`PEAK_FILE`]. The folder is the job's to write to, so it may be anything.
#[derive(Debug)]
enum Peak {
    Mib(u64),
    Text(&'static str),
    Missing,
    /// To a file that holds a good figure.
    Link,
    Directory,
    /// Opening it would wait for a writer.
    Pipe,
}

impl Peak {
    fn put(&self, root: &Path) -> Result<()> {
        let path = root.join(PEAK_FILE);
        match self {
            Self::Mib(mib) => fs::write(path, format!("{}\n", mib << 20))?,
            Self::Text(text) => fs::write(path, text)?,
            Self::Missing => {}
            Self::Link => {
                let target = root.join("elsewhere");
                fs::write(&target, format!("{}\n", CAP_MIB << 20))?;
                std::os::unix::fs::symlink(target, path)?;
            }
            Self::Directory => fs::create_dir(path)?,
            Self::Pipe => {
                ensure!(Command::new("mkfifo").arg(&path).status()?.success());
                // Frees a Cleanup that waits on it, so the test fails instead of hanging.
                std::thread::spawn(move || {
                    std::thread::sleep(PATIENCE);
                    let _ = fs::OpenOptions::new().write(true).open(path);
                });
            }
        }
        Ok(())
    }
}

/// The lines about how much of a work folder in memory a job used.
fn use_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|line| line.contains("its work folder in memory"))
        .collect()
}

/// Cleanup's one line has what the folder holds at the end and the runner's memory peak, with the
/// cap, and warns when either is over 80% of it. The peak counts more than the folder, so the line
/// never calls it the folder's use and says only that the folder may have come near its cap. A
/// peak that cannot be read is said to be so, and never fails or delays Cleanup.
#[tokio::test]
async fn cleanup_warns_of_a_memory_peak_over_80_percent_that_the_end_figure_hides() -> Result<()> {
    let Some(directory) = rerun(
        "cleanup_warns_of_a_memory_peak_over_80_percent_that_the_end_figure_hides",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    // 80% of the cap of 2,560 MiB is 2,048 MiB.
    for (end_mib, peak, level) in [
        (40, Peak::Mib(2049), "WARN"),
        (40, Peak::Mib(2048), "INFO"),
        (2100, Peak::Mib(2200), "WARN"),
        (40, Peak::Missing, "INFO"),
        (2100, Peak::Missing, "WARN"),
        (40, Peak::Text(""), "INFO"),
        (40, Peak::Text("max\n"), "INFO"),
        (40, Peak::Text("-2362232012\n"), "INFO"),
        (40, Peak::Text("2362232012 bytes\n"), "INFO"),
        // More than fits in 64 bits.
        (40, Peak::Text("99999999999999999999999\n"), "INFO"),
        (40, Peak::Link, "INFO"),
        (40, Peak::Directory, "INFO"),
        (40, Peak::Pipe, "INFO"),
    ] {
        let case = format!("{end_mib} MiB at the end, {peak:?} the peak");
        let stand_in = StandIn::fresh(&directory)?;
        let runtime = stand_in.runtime(Some("merge-queue=2560"));
        let runner = Runner::named("merge-queue-1a2b3c4d")?;
        runner.started(&runtime).await?;
        ensure!(stand_in.in_memory(&runner)?, "not in memory\n{}", log());
        let (size, used) = (CAP_MIB << 10, end_mib << 10);
        stand_in.set(
            "df",
            &format!(
                "Filesystem 1024-blocks Used Available Capacity Mounted on\ntmpfs {size} {used} {} {}% /gridops-work\n",
                size - used,
                used * 100 / size
            ),
        )?;
        peak.put(&stand_in.runner_root(&runner))?;
        clear_log();
        let began = Instant::now();
        runner.clean(&runtime).await.context(case.clone())?;
        ensure!(began.elapsed() < PATIENCE, "{case}: Cleanup waited for it");
        stand_in.nothing_left(&runner, &case)?;

        let log = log();
        let lines = use_lines(&log);
        ensure!(
            lines.len() == 1
                && lines[0].contains(level)
                && lines[0].contains(&format!("{end_mib} MiB"))
                && lines[0].contains(&format!("{CAP_MIB} MiB")),
            "{case}: expected one {level} line with \"{end_mib} MiB\" and \"{CAP_MIB} MiB\", got {lines:#?} in:\n{log}"
        );
        let line = lines[0];
        if let Peak::Mib(peak_mib) = peak {
            ensure!(
                line.contains("memory peak")
                    && line.contains(&format!("{peak_mib} MiB"))
                    && !line.contains(&format!("{peak_mib} MiB in its work folder"))
                    && !line.contains("could not be read"),
                "{case}: the line does not give {peak_mib} MiB as the runner's memory peak: {line}"
            );
            ensure!(
                end_mib > 2048 || level == "INFO" || line.contains(" may "),
                "{case}: the line does not say that the folder only may have come near: {line}"
            );
        } else {
            ensure!(
                line.contains("memory peak could not be read"),
                "{case}: the line does not say that the peak could not be read: {line}"
            );
        }
    }

    // Neither figure: the line it had before.
    let stand_in = StandIn::fresh(&directory)?;
    let runtime = stand_in.runtime(Some("merge-queue=2560"));
    let runner = Runner::named("merge-queue-1a2b3c4d")?;
    runner.started(&runtime).await?;
    clear_log();
    runner.clean(&runtime).await?;
    let log = log();
    let lines = use_lines(&log);
    ensure!(
        lines.len() == 1
            && lines[0].contains("INFO")
            && lines[0].contains("Could not read how much of its work folder in memory the job in"),
        "neither figure: {lines:#?} in:\n{log}"
    );
    Ok(())
}

/// `script` without the part that records the memory peak (#418).
fn without_recording(script: &str) -> Result<String> {
    const LAST: &str = "trap gridops_record_memory_peak EXIT\n";
    let start = script
        .find("gridops_record_memory_peak() {")
        .context("the script has no part that records the memory peak")?;
    let end = script.find(LAST).context("the script sets no trap")? + LAST.len();
    Ok(format!("{}{}", &script[..start], &script[end..]))
}

/// The memory peak of this process's own cgroup, where the machine has one: what a runner's script
/// run by the test finds.
fn own_memory_peak() -> Option<u64> {
    let cgroup = fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let peak = fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.peak")).ok()?;
    peak.trim().parse().ok()
}

/// Only the script of a runner whose work folder is in memory records its memory peak: that part is
/// all it has more than the script of a folder on disk, one that went there after all included. The
/// recording never changes how the runner's container exits, whether it can write or not, and a
/// pipe in its way does not keep the container.
#[tokio::test]
async fn only_a_runner_with_its_folder_in_memory_records_its_memory_peak_as_it_exits() -> Result<()>
{
    let Some(directory) = rerun(
        "only_a_runner_with_its_folder_in_memory_records_its_memory_peak_as_it_exits",
        STAND_IN,
    )?
    else {
        return Ok(());
    };
    let script = |stand_in: &StandIn, runner: &Runner| -> Result<String> {
        stand_in.created(runner)?.pop().context("a script")
    };
    let ephemeral = Runner::named("merge-queue-1a2b3c4d")?;
    let persistent = Runner {
        mode: RunnerMode::Persistent,
        material: registration("merge-queue-1a2b3c4d"),
        ..Runner::named("merge-queue-1a2b3c4d")?
    };
    let alone = Runner {
        socket: false,
        ..Runner::named("merge-queue-1a2b3c4d")?
    };
    let listed = Some("merge-queue=2560");
    let mut expected = Vec::new();
    for runner in [&ephemeral, &persistent] {
        let stand_in = StandIn::fresh(&directory)?;
        runner.started(&stand_in.runtime(listed)).await?;
        ensure!(stand_in.in_memory(runner)?, "not in memory\n{}", log());
        expected.push(without_recording(&script(&stand_in, runner)?)?);
    }
    let stand_in = StandIn::fresh(&directory)?;
    alone.started(&stand_in.runtime(listed)).await?;
    ensure!(
        !script(&stand_in, &alone)?.contains("memory_peak"),
        "a runner without the socket records its memory peak"
    );
    for (case, runner, setting, fail) in [
        ("off", &ephemeral, None, ""),
        ("off, persistent", &persistent, None, ""),
        ("another pool", &ephemeral, Some("linux-x=2560"), ""),
        ("on disk after all", &ephemeral, listed, "create-volume"),
    ] {
        let stand_in = StandIn::fresh(&directory)?;
        stand_in.set("fail", fail)?;
        runner.started(&stand_in.runtime(setting)).await?;
        assert_eq!(
            script(&stand_in, runner)?,
            expected[usize::from(runner.mode == RunnerMode::Persistent)],
            "{case}: more than the recording differs"
        );
    }

    for (case, runner, exits) in [
        ("ephemeral", &ephemeral, 7),
        ("persistent", &persistent, 7),
        // Under `set -e`, before the runner runs.
        ("a registration that fails", &persistent, 3),
    ] {
        for at_the_path in ["nothing", "a folder", "a pipe"] {
            let writable = at_the_path == "nothing";
            let case = format!("{case}, {at_the_path} at the path");
            let stand_in = StandIn::fresh(&directory)?;
            runner.started(&stand_in.runtime(listed)).await?;
            ensure!(stand_in.in_memory(runner)?, "not in memory\n{}", log());
            let script = script(&stand_in, runner)?;
            ensure!(
                script.contains("memory.peak") && script.contains(PEAK_FILE),
                "{case}: the script does not record memory.peak in {PEAK_FILE}"
            );
            let image = tempfile::Builder::new()
                .prefix("gridops-work-image-")
                .tempdir()?;
            for (name, status) in [("run.sh", 7), ("config.sh", if exits == 3 { 3 } else { 0 })] {
                let path = image.path().join(name);
                fs::write(&path, format!("#!/bin/bash\nexit {status}\n"))?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            }
            let peak = stand_in.runner_root(runner).join(PEAK_FILE);
            let stubs = image.path().join("stubs");
            fs::create_dir(&stubs)?;
            match at_the_path {
                // Even root cannot write a file where a folder is.
                "a folder" => fs::create_dir(&peak)?,
                // As if a process of the job put it there just after the script's `rm`.
                "a pipe" => {
                    ensure!(Command::new("mkfifo").arg(&peak).status()?.success());
                    let rm = stubs.join("rm");
                    fs::write(&rm, "#!/bin/bash\n")?;
                    fs::set_permissions(&rm, fs::Permissions::from_mode(0o755))?;
                }
                _ => {}
            }
            let args = stand_in.created(runner)?;
            let path = std::env::var("PATH")?;
            let mut command = Command::new("timeout");
            command
                .args(["-s", "KILL", "60", "bash", "-c", &script])
                .env("PATH", format!("{}:{path}", stubs.display()))
                .current_dir(image.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for variable in pairs(&args, "-e") {
                let (name, value) = variable.split_once('=').context("a variable")?;
                command.env(name, value);
            }
            let mut child = command.spawn()?;
            child
                .stdin
                .take()
                .context("no stdin")?
                .write_all(b"fake-secret\n")?;
            let output = child.wait_with_output()?;
            ensure!(
                output.status.code() == Some(exits),
                "{case}: the container would exit {:?}, not {exits}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            let Some(most) = writable.then(own_memory_peak).flatten() else {
                continue;
            };
            let recorded = fs::read_to_string(&peak)
                .with_context(|| format!("{case}: nothing is recorded in {PEAK_FILE}"))?;
            let bytes: u64 = recorded
                .trim_end_matches('\n')
                .parse()
                .with_context(|| format!("{case}: not a number of bytes: {recorded:?}"))?;
            // The peak only grows, and the script ran in this cgroup before it was read here.
            ensure!(
                bytes > 0 && bytes <= most,
                "{case}: recorded {bytes}, and the cgroup's peak is {most}"
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// On a real Docker daemon
// ---------------------------------------------------------------------------------------------

/// The machine's own `docker`, except for what `fail` names: `volume-create` fails, `create` (a
/// runner's) fails, and with `bad-mount` a volume is made with an option the kernel refuses, so
/// it cannot be mounted when a container starts.
const REAL: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
PATH=${PATH#"$d:"}
fail=$(cat "$d/fail" 2>/dev/null)
case "$fail:$1:$2" in
  volume-create:volume:create) echo "Error response from daemon: test: no volume" >&2; exit 1 ;;
  create:create:-i) echo "Error response from daemon: test: no container" >&2; exit 1 ;;
  bad-mount:volume:create)
    args=()
    for a in "$@"; do case "$a" in o=*|--opt=o=*) a="$a,gridops-test-bad-option" ;; esac; args+=("$a"); done
    exec docker "${args[@]}" ;;
esac
exec docker "$@"
"#;

/// A small cap and a limit it fits.
const SMALL_CAP_MIB: u64 = 64;
const SMALL_LIMIT_MIB: u64 = PROCESSES_MIB + SMALL_CAP_MIB;
const SMALL: &str = "gridops-test=64";
const POOL: &str = "gridops-test";

/// A test's own runner image, made from `GRIDOPS_WORK_TEST_IMAGE` (default `debian:bookworm-slim`,
/// already pulled), state folders, and every runner it started. Drop removes them all.
struct Machine {
    directory: PathBuf,
    root: tempfile::TempDir,
    image: String,
    image_id: String,
    socket: String,
    runners: Mutex<Vec<PreparedEnvironmentId>>,
}

impl Machine {
    fn new(directory: &Path) -> Result<Self> {
        let base = std::env::var("GRIDOPS_WORK_TEST_IMAGE")
            .unwrap_or_else(|_| "debian:bookworm-slim".to_owned());
        let root = tempfile::Builder::new()
            .prefix("gridops-work-state-")
            .tempdir()?;
        // A runner that waits for its job; the tests run the job's steps with `docker exec`.
        let runner = root.path().join("image").join("actions-runner");
        fs::create_dir_all(&runner)?;
        let run = runner.join("run.sh");
        fs::write(
            &run,
            "#!/bin/bash\necho $$ > /tmp/runner.pid\nexec sleep 900\n",
        )?;
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755))?;
        let id = Uuid::new_v4();
        let image = format!("gridops-test-work-in-memory:{id}");
        let staging = format!("gridops-test-image-{id}");
        docker(&["create", "--pull=never", "--name", &staging, &base, "true"]).with_context(
            || format!("the real-Docker tests need the image {base} on this machine"),
        )?;
        let made = docker(&[
            "cp",
            &runner.display().to_string(),
            &format!("{staging}:/actions-runner"),
        ])
        .and_then(|_| {
            docker(&[
                "commit",
                "--change",
                "WORKDIR /actions-runner",
                &staging,
                &image,
            ])
        });
        docker(&["rm", "-f", &staging])?;
        made?;
        let image_id = docker(&["image", "inspect", "-f", "{{.Id}}", &image])?;
        let machine = Self {
            directory: directory.to_path_buf(),
            root,
            image,
            image_id,
            socket: std::env::var("DOCKER_HOST")
                .ok()
                .and_then(|host| host.strip_prefix("unix://").map(str::to_owned))
                .unwrap_or_else(|| SOCKET.to_owned()),
            runners: Mutex::default(),
        };
        clear_log();
        Ok(machine)
    }

    /// The state folder of the agent `agent`: two agents may share one daemon.
    fn root(&self, agent: &str) -> Result<PathBuf> {
        let root = self.root.path().join(agent);
        let hex = self.image_id.trim_start_matches("sha256:");
        fs::create_dir_all(root.join("externals").join(hex))?;
        Ok(root)
    }

    fn runtime(&self, agent: &str, setting: Option<&str>) -> Result<DockerRuntime> {
        let runtime = DockerRuntime::new(Some("none".to_owned()), Some(self.socket.clone()))
            .with_shared_roots(&self.root(agent)?)
            .with_available_memory(|| Some(PLENTY_MIB));
        Ok(match setting {
            Some(setting) => runtime.with_work_in_memory(setting),
            None => runtime,
        })
    }

    fn runner(&self, pool: &str) -> Result<Runner> {
        let runner = Runner {
            image: self.image.clone(),
            limit_mib: SMALL_LIMIT_MIB,
            ..Runner::named(&format!("{pool}-1a2b3c4d"))?
        };
        self.runners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(runner.environment);
        Ok(runner)
    }

    fn fail(&self, what: &str) -> Result<()> {
        Ok(fs::write(self.directory.join("fail"), what)?)
    }

    fn work(&self, agent: &str, runner: &Runner) -> PathBuf {
        self.root
            .path()
            .join(agent)
            .join("work")
            .join(runner.environment.to_string())
    }

    /// A container the job starts through the socket: the daemon behind it is this one, and it
    /// resolves `mount` on the host as it would for the job.
    fn sibling(&self, mount: &[&str], script: &str) -> Result<String> {
        let mut args = vec!["run", "--rm", "--pull=never", "--network", "none"];
        args.extend(mount);
        args.extend([self.image.as_str(), "/bin/bash", "-c", script]);
        docker(&args)
    }

    /// The volumes of `runner`, and its containers, by the environment id in their names or, for a
    /// container, by a volume of the runner it mounts.
    fn owned(environment: PreparedEnvironmentId) -> Result<(Vec<String>, HashSet<String>)> {
        let lines = |text: String| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let volumes = lines(docker(&[
            "volume",
            "ls",
            "-q",
            "--filter",
            &format!("name={environment}"),
        ])?);
        let mut containers = HashSet::new();
        for filter in volumes
            .iter()
            .map(|volume| format!("volume={volume}"))
            .chain([
                format!("name={environment}"),
                format!("label={LABEL}={environment}"),
            ])
        {
            containers.extend(lines(docker(&["ps", "-aq", "--filter", &filter])?));
        }
        Ok((volumes, containers))
    }

    fn left(&self, agent: &str, runner: &Runner) -> Result<Vec<String>> {
        let (volumes, containers) = Self::owned(runner.environment)?;
        let mut left: Vec<String> = volumes.into_iter().chain(containers).collect();
        let work = self.work(agent, runner);
        if fs::symlink_metadata(&work).is_ok() {
            left.push(work.display().to_string());
        }
        Ok(left)
    }

    fn nothing_left(&self, agent: &str, runner: &Runner, when: &str) -> Result<()> {
        let left = self.left(agent, runner)?;
        ensure!(left.is_empty(), "{when}: left behind: {left:?}\n{}", log());
        Ok(())
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.fail("");
        let runners =
            std::mem::take(&mut *self.runners.lock().unwrap_or_else(PoisonError::into_inner));
        for environment in runners {
            let Ok((volumes, containers)) = Self::owned(environment) else {
                continue;
            };
            for container in containers {
                let _ = docker(&["rm", "-f", "-v", &container]);
            }
            for volume in volumes {
                let _ = docker(&["volume", "rm", &volume]);
            }
        }
        // A job's files are not this user's to delete.
        let _ = self.sibling(
            &["-v", &format!("{}:/state", self.root.path().display())],
            "find /state -mindepth 1 -delete",
        );
        let _ = docker(&["rmi", "-f", &self.image]);
    }
}

impl Runner {
    /// A step of the job, as the container's root.
    fn step(&self, script: &str) -> Result<String> {
        self.step_as("0", script)
    }

    fn step_as(&self, user: &str, script: &str) -> Result<String> {
        docker(&[
            "exec",
            "-u",
            user,
            &self.container(),
            "/bin/bash",
            "-c",
            script,
        ])
    }

    /// Ends the job: the runner exits, and with it its container, as an ephemeral one does.
    async fn finish(&self) -> Result<()> {
        self.step("kill $(cat /tmp/runner.pid)")?;
        let deadline = Instant::now() + Duration::from_secs(20);
        while docker(&["inspect", "-f", "{{.State.Running}}", &self.container()])? == "true" {
            ensure!(Instant::now() < deadline, "the runner did not exit");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }
}

/// A job finds the folder as it is today: same path, owner and mode, and the containers it starts
/// read and write the same files. But none of it is on disk, and it counts in the runner's memory
/// limit, with no swap.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn a_job_and_its_containers_share_the_folder_as_on_disk_and_nothing_of_it_is_on_disk()
-> Result<()> {
    let Some(directory) = rerun(
        "a_job_and_its_containers_share_the_folder_as_on_disk_and_nothing_of_it_is_on_disk",
        REAL,
    )?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory)?;
    let on_disk = machine.runner(POOL)?;
    on_disk.started(&machine.runtime("agent", None)?).await?;
    let in_memory = machine.runner(POOL)?;
    in_memory
        .started(&machine.runtime("agent", Some(SMALL))?)
        .await?;

    let look = |runner: &Runner| {
        let work = machine.work("agent", runner).display().to_string();
        runner.step(&format!("stat -c '%u:%g %a %F' {work}"))
    };
    assert_eq!(look(&in_memory)?, look(&on_disk)?, "owner, mode or kind");
    let limits = docker(&[
        "inspect",
        "-f",
        "{{.HostConfig.Memory}} {{.HostConfig.MemorySwap}}",
        &in_memory.container(),
    ])?;
    let bytes = SMALL_LIMIT_MIB * 1024 * 1024;
    assert_eq!(limits, format!("{bytes} {bytes}"), "memory and swap limits");

    let work = machine.work("agent", &in_memory);
    let path = work.display().to_string();
    let kind = in_memory.step(&format!(
        "stat -f -c %T {path}; dd if=/dev/zero of={path}/build bs=1M count=20 status=none; echo checkout > {path}/from-job"
    ))?;
    assert_eq!(kind, "tmpfs");
    let charged: u64 = in_memory
        .step("sed -n 's/^shmem //p' /sys/fs/cgroup/memory.stat")?
        .parse()?;
    ensure!(
        charged >= 20 * 1024 * 1024,
        "the folder's pages are not charged to the runner: {charged} bytes"
    );
    for (mount, name) in [
        (["-v".to_owned(), format!("{path}:/there")], "v"),
        (
            [
                "--mount".to_owned(),
                format!("type=bind,src={path},dst=/there"),
            ],
            "mount",
        ),
    ] {
        let mount: Vec<&str> = mount.iter().map(String::as_str).collect();
        let read = machine.sibling(
            &mount,
            &format!("cat /there/from-job; echo from-{name} > /there/{name}"),
        )?;
        assert_eq!(read, "checkout", "{mount:?}");
        assert_eq!(
            in_memory.step(&format!("cat {path}/{name}"))?,
            format!("from-{name}")
        );
    }

    ensure!(
        fs::symlink_metadata(&work)?.file_type().is_symlink(),
        "{path} is not a link"
    );
    let work_root = machine.root("agent")?.join("work");
    let mut expected = [
        in_memory.environment.to_string(),
        on_disk.environment.to_string(),
    ];
    expected.sort();
    assert_eq!(entries(&work_root)?, expected, "the work root on disk");
    Ok(())
}

/// A job that outgrows the cap gets "No space left on device" and goes on; no process is killed,
/// and another job's folder has all its room.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn a_full_folder_is_an_error_that_kills_nothing_and_takes_no_other_jobs_room() -> Result<()> {
    let Some(directory) = rerun(
        "a_full_folder_is_an_error_that_kills_nothing_and_takes_no_other_jobs_room",
        REAL,
    )?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory)?;
    let runtime = machine.runtime("agent", Some(SMALL))?;
    let (full, other) = (machine.runner(POOL)?, machine.runner(POOL)?);
    full.started(&runtime).await?;
    other.started(&runtime).await?;
    // Never fill a disk: without the volume there is nothing to prove.
    for runner in [&full, &other] {
        let work = machine.work("agent", runner);
        let kind = runner.step(&format!("stat -f -c %T {}", work.display()))?;
        ensure!(kind == "tmpfs", "on {kind}, not in memory\n{}", log());
    }
    let write = |runner: &Runner, mib: u64| {
        let file = machine.work("agent", runner).join("build");
        runner.step(&format!(
            "dd if=/dev/zero of={} bs=1M count={mib} 2>&1 | grep -o 'No space left on device'; sed -n 's/^oom_kill //p' /sys/fs/cgroup/memory.events; echo going-on",
            file.display()
        ))
    };
    assert_eq!(
        write(&full, SMALL_CAP_MIB + 16)?,
        "No space left on device\n0\ngoing-on"
    );
    assert_eq!(write(&other, SMALL_CAP_MIB - 4)?, "0\ngoing-on");
    for runner in [&full, &other] {
        let state = docker(&[
            "inspect",
            "-f",
            "{{.State.Running}} {{.State.OOMKilled}}",
            &runner.container(),
        ])?;
        assert_eq!(state, "true false");
    }
    Ok(())
}

/// The fallbacks on a real daemon: the job runs, and what it writes is on the host's disk at the
/// usual path.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn every_fallback_runs_the_job_with_its_folder_on_disk() -> Result<()> {
    let Some(directory) = rerun("every_fallback_runs_the_job_with_its_folder_on_disk", REAL)?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory)?;
    let too_large = format!("{POOL}={}", SMALL_CAP_MIB + 1);
    for (case, setting, pool, available, fail) in [
        ("no setting", None, POOL, PLENTY_MIB, ""),
        ("malformed", Some("gridops-test=64MB"), POOL, PLENTY_MIB, ""),
        (
            "pool not listed",
            Some(SMALL),
            "gridops-other",
            PLENTY_MIB,
            "",
        ),
        (
            "a longer pool name",
            Some(SMALL),
            "gridops-test-x",
            PLENTY_MIB,
            "",
        ),
        (
            "a shorter pool name",
            Some(SMALL),
            "gridops",
            PLENTY_MIB,
            "",
        ),
        (
            "does not fit",
            Some(too_large.as_str()),
            POOL,
            PLENTY_MIB,
            "",
        ),
        ("short of memory", Some(SMALL), POOL, SMALL_LIMIT_MIB, ""),
        ("no volume", Some(SMALL), POOL, PLENTY_MIB, "volume-create"),
        ("no mount", Some(SMALL), POOL, PLENTY_MIB, "bad-mount"),
        ("link taken", Some(SMALL), POOL, PLENTY_MIB, "taken"),
    ] {
        machine.fail(fail)?;
        clear_log();
        let runtime = machine
            .runtime("agent", setting)?
            .with_available_memory(move || Some(available));
        let runner = machine.runner(pool)?;
        let work = machine.work("agent", &runner);
        if fail == "taken" {
            fs::create_dir_all(&work)?;
        }
        runner
            .started(&runtime)
            .await
            .with_context(|| case.to_owned())?;
        runner.step(&format!("echo job > {}/output", work.display()))?;
        ensure!(
            fs::symlink_metadata(&work)?.is_dir()
                && fs::read_to_string(work.join("output"))? == "job\n",
            "{case}: the job's file is not on disk\n{}",
            log()
        );
        let (volumes, _) = Machine::owned(runner.environment)?;
        ensure!(volumes.is_empty(), "{case}: {volumes:?} left");
        if setting.is_some() {
            says_why(case, "")?;
        }
        machine.fail("")?;
        runner.clean(&runtime).await?;
        machine.nothing_left("agent", &runner, case)?;
    }
    Ok(())
}

/// No volume and no link outlives its runner: after Cleanup, after a failed Start, and after the
/// sweep of an agent that restarted. The sweep leaves the runners that still have a container
/// alone, running or not, and every other agent's.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn cleanup_a_failed_start_and_the_sweep_at_start_leave_no_volume_and_no_link() -> Result<()> {
    let Some(directory) = rerun(
        "cleanup_a_failed_start_and_the_sweep_at_start_leave_no_volume_and_no_link",
        REAL,
    )?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory)?;
    let runtime = machine.runtime("agent", Some(SMALL))?;
    let other_agent = machine.runtime("other-agent", Some(SMALL))?;

    machine.fail("create")?;
    let failed = machine.runner(POOL)?;
    let response = failed.start(&runtime).await?;
    ensure!(
        matches!(response, HelperResponse::Failed { .. }),
        "{response:?}"
    );
    machine.nothing_left("agent", &failed, "after a failed Start")?;
    machine.fail("")?;

    let (running, ended, crashed, link_only) = (
        machine.runner(POOL)?,
        machine.runner(POOL)?,
        machine.runner(POOL)?,
        machine.runner(POOL)?,
    );
    for runner in [&running, &ended, &crashed, &link_only] {
        runner.started(&runtime).await?;
        ensure!(
            fs::symlink_metadata(machine.work("agent", runner))?
                .file_type()
                .is_symlink(),
            "not in memory\n{}",
            log()
        );
    }
    let foreign = machine.runner(POOL)?;
    foreign.started(&other_agent).await?;
    ended.finish().await?;
    for runner in [&crashed, &foreign, &link_only] {
        docker(&["rm", "-f", "-v", &runner.container()])?;
    }
    let (volumes, containers) = Machine::owned(link_only.environment)?;
    for container in containers {
        docker(&["rm", "-f", &container])?;
    }
    for volume in volumes {
        docker(&["volume", "rm", &volume])?;
    }
    let foreign_before = machine.left("other-agent", &foreign)?;
    ensure!(foreign_before.len() >= 2, "{foreign_before:?}");

    // The agent restarts, with the setting gone.
    let restarted = machine.runtime("agent", None)?;
    restarted.sweep_work_in_memory().await;
    machine.nothing_left("agent", &crashed, "after the sweep")?;
    machine.nothing_left("agent", &link_only, "after the sweep, a link alone")?;
    assert_eq!(
        machine.left("other-agent", &foreign)?,
        foreign_before,
        "the sweep touched another agent's"
    );
    let work = machine.work("agent", &running).display().to_string();
    machine.sibling(
        &["-v", &format!("{work}:/there")],
        "echo still-here > /there/file",
    )?;
    assert_eq!(running.step(&format!("cat {work}/file"))?, "still-here");
    ensure!(
        !Machine::owned(ended.environment)?.0.is_empty(),
        "the sweep took the folder of a runner that waits for its Cleanup"
    );

    running.clean(&restarted).await?;
    machine.nothing_left("agent", &running, "after Cleanup of a running runner")?;
    ended.clean(&restarted).await?;
    machine.nothing_left("agent", &ended, "after Cleanup of an ended runner")?;
    other_agent.sweep_work_in_memory().await;
    machine.nothing_left("other-agent", &foreign, "after its own agent's sweep")
}

/// Writes a finished `@actions/tool-cache` entry in `cache`.
fn write_tool(cache: &Path, tool: &str, version: &str) -> Result<()> {
    let folder = cache.join(tool).join(version);
    let program = folder.join(ARCH).join("bin").join(tool);
    fs::create_dir_all(program.parent().context("bin")?)?;
    fs::write(&program, format!("{tool} {version}\n"))?;
    fs::write(folder.join(format!("{ARCH}.complete")), "")?;
    Ok(())
}

const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};

/// The runner cache works as on disk, for the job and for a container it starts: a stored tool is
/// there for the job, a container sees an empty writable place for it, and what either adds is
/// harvested at Cleanup, with the Go versions the checkouts ask for. That is after the runner has
/// exited, when Docker would already have unmounted a volume nothing else holds. A link the job
/// made leads nowhere: neither the harvest nor the Go read follows it, not even in place of
/// `_tool` itself.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn the_harvest_and_the_go_versions_survive_the_runner_and_follow_no_link_of_the_job()
-> Result<()> {
    let Some(directory) = rerun(
        "the_harvest_and_the_go_versions_survive_the_runner_and_follow_no_link_of_the_job",
        REAL,
    )?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory)?;
    let root = machine.root("agent")?;
    let cache = RunnerCache::new(root.clone(), BYTES_PER_GB).with_go_prefetch(true);
    let earlier = machine.root.path().join("earlier-job");
    write_tool(&earlier, "node", "20.0.0")?;
    ensure!(cache.harvest(&earlier).await? == 1, "the stored tool");
    // On the host, outside every folder of the runner: what a followed link would reach.
    let secret = machine.root.path().join("secret");
    write_tool(&secret, "stolen", "1.0.0")?;
    fs::write(secret.join("go.mod"), "module secret\n\ngo 1.97.5\n")?;
    let secret = secret.display().to_string();
    let runtime = machine
        .runtime("agent", Some(SMALL))?
        .with_runner_cache(cache.clone());

    let runner = machine.runner(POOL)?;
    runner.started(&runtime).await?;
    let work = machine.work("agent", &runner).display().to_string();
    let kind = runner.step(&format!("stat -f -c %T {work}"))?;
    ensure!(kind == "tmpfs", "on {kind}, not in memory\n{}", log());
    let stored = runner.step(&format!(
        "test -f {work}/_tool/node/20.0.0/{ARCH}.complete && cat {work}/_tool/node/20.0.0/{ARCH}/bin/node"
    ))?;
    assert_eq!(stored, "node 20.0.0", "the stored tool in the runner");
    // A job of any user may add a version of a stored tool, and a new tool.
    let add = |tool: &str, version: &str, root: &str| {
        format!(
            "set -e; umask 077; mkdir -p {root}/{tool}/{version}/{ARCH}/bin; echo '{tool} {version}' > {root}/{tool}/{version}/{ARCH}/bin/{tool}; touch {root}/{tool}/{version}/{ARCH}.complete; "
        )
    };
    let tools = format!("{work}/_tool");
    runner.step_as("1001", &add("node", "21.0.0", &tools))?;
    runner.step_as("1001", &add("ruby", "3.4.0", &tools))?;
    let mount = format!("{tools}:/__t");
    machine.sibling(
        &["-u", "1002", "-v", &mount],
        &format!(
            "set -e; test -d /__t/node/20.0.0; test ! -e /__t/node/20.0.0/{ARCH}.complete; touch /__t/node/20.0.0/try; rm /__t/node/20.0.0/try; {}",
            add("python", "3.13.0", "/__t")
        ),
    )?;
    runner.step(&format!(
        "set -e; mkdir -p {work}/app/app {work}/evil/evil
         printf 'module app\\n\\ngo 1.98.3\\n' > {work}/app/app/go.mod
         ln -s {secret}/go.mod {work}/evil/evil/go.mod
         ln -s {secret}/stolen {tools}/stolen
         {}
         ln -s /etc/passwd {tools}/linked/1.0.0/{ARCH}/bin/passwd",
        add("linked", "1.0.0", &tools)
    ))?;
    runner.finish().await?;
    runner.clean(&runtime).await?;
    machine.nothing_left("agent", &runner, "after the harvest")?;

    let store = cache.root().join("tools").join("store");
    for (tool, version) in [("node", "21.0.0"), ("ruby", "3.4.0"), ("python", "3.13.0")] {
        let unit = store.join(tool).join(version).join(format!("{ARCH}.unit"));
        assert_eq!(
            fs::read_to_string(unit.join(ARCH).join("bin").join(tool))
                .with_context(|| format!("{tool} was not harvested\n{}", log()))?,
            format!("{tool} {version}\n")
        );
    }
    let versions = |cache: &RunnerCache| {
        cache
            .go_requests()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(versions(&cache), ["1.98.3"], "{}", log());

    // A container of the job can put a link where `_tool` was, and one where a checkout was.
    let runner = machine.runner(POOL)?;
    runner.started(&runtime).await?;
    let work = machine.work("agent", &runner).display().to_string();
    machine.sibling(
        &["-v", &format!("{work}:/there")],
        &format!(
            "set -e; mv /there/_tool /there/moved; ln -s {secret} /there/_tool; mkdir /there/repo; ln -s {secret} /there/repo/repo"
        ),
    )?;
    runner.finish().await?;
    runner.clean(&runtime).await?;
    machine.nothing_left("agent", &runner, "after a job's links")?;
    for refused in ["stolen", "linked"] {
        ensure!(
            !store.join(refused).exists(),
            "{refused} reached the store: a link of the job was followed"
        );
    }
    assert_eq!(versions(&cache), ["1.98.3"], "a link to a go.mod was read");
    ensure!(Path::new(&secret).join("go.mod").is_file());
    Ok(())
}

/// Cleanup logs once how much of the folder the job used, with the cap, and warns over 80%. The
/// job under it writes little: the runner's memory peak (#418), which also warns, counts its
/// processes and page cache too, and must stay under 80% of the small cap.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn the_use_of_the_folder_is_logged_once_with_its_cap_and_warned_of_over_80_percent()
-> Result<()> {
    let Some(directory) = rerun(
        "the_use_of_the_folder_is_logged_once_with_its_cap_and_warned_of_over_80_percent",
        REAL,
    )?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory)?;
    let runtime = machine.runtime("agent", Some(SMALL))?;
    for (mib, level) in [(8, "INFO"), (58, "WARN")] {
        let runner = machine.runner(POOL)?;
        runner.started(&runtime).await?;
        let work = machine.work("agent", &runner).display().to_string();
        let kind = runner.step(&format!("stat -f -c %T {work}"))?;
        ensure!(kind == "tmpfs", "on {kind}, not in memory\n{}", log());
        runner.step(&format!(
            "dd if=/dev/zero of={work}/build bs=1M count={mib} status=none"
        ))?;
        runner.finish().await?;
        clear_log();
        runner.clean(&runtime).await?;
        let log = log();
        let lines: Vec<&str> = log
            .lines()
            .filter(|line| {
                line.to_ascii_lowercase().contains("work folder") && line.contains("64 MiB")
            })
            .collect();
        ensure!(
            lines.len() == 1
                && lines[0].contains(level)
                && lines[0].contains(&format!("ended with {mib} MiB")),
            "expected one {level} line with \"work folder\", \"ended with {mib} MiB\" and \"64 MiB\", got {lines:#?} in:\n{log}"
        );
    }
    Ok(())
}

/// #418: a job that fills its folder and then empties it ends with a low figure, and would fail
/// unannounced once it needs a little more. Its runner's memory peak still shows it.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn a_job_that_filled_its_folder_and_emptied_it_is_warned_of() -> Result<()> {
    let Some(directory) = rerun(
        "a_job_that_filled_its_folder_and_emptied_it_is_warned_of",
        REAL,
    )?
    else {
        return Ok(());
    };
    let machine = Machine::new(&directory)?;
    let runtime = machine.runtime("agent", Some(SMALL))?;
    let runner = machine.runner(POOL)?;
    runner.started(&runtime).await?;
    let work = machine.work("agent", &runner).display().to_string();
    let kind = runner.step(&format!("stat -f -c %T {work}"))?;
    ensure!(kind == "tmpfs", "on {kind}, not in memory\n{}", log());
    runner.step(&format!(
        "dd if=/dev/zero of={work}/build bs=1M count=58 status=none && rm {work}/build"
    ))?;
    runner.finish().await?;
    clear_log();
    runner.clean(&runtime).await?;
    let log = log();
    let lines = use_lines(&log);
    ensure!(
        lines.len() == 1
            && lines[0].contains("WARN")
            && lines[0].contains(" 0 MiB in its work folder")
            && lines[0].contains("64 MiB")
            && !lines[0].contains("could not be read"),
        "expected one WARN line with \" 0 MiB in its work folder\", the peak and \"64 MiB\", got {lines:#?} in:\n{log}"
    );
    machine.nothing_left("agent", &runner, "after Cleanup")
}
