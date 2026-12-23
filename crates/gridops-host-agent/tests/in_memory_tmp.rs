//! #394: a pool can keep its runners' `/tmp` in memory, so the throwaway files its jobs write
//! never reach the machine's disk.
//!
//! - Off (the default), the runner container is created with exactly the arguments it had before
//!   #394.
//! - On, the only difference is one `--tmpfs`: `/tmp`, writable, executable, mode 1777, `nosuid`
//!   and `nodev`, capped at the size the server sent.
//! - The agent declares that it can do this, so the server sends the setting only to an agent that
//!   understands it (an older one refuses a command with a field it doesn't know).
//! - On a real Docker daemon (`--ignored`), a job that fills `/tmp` gets "No space left on device"
//!   and keeps running: it is not killed for memory.
//!
//! The runtime runs `docker` from `PATH`, which a test can't change for its own process, so each
//! test reruns itself with a stand-in `docker` first on it (the `docker_runtime.rs` pattern).

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context as _, Result, ensure};
use gridops_core::{
    fleet::{
        Architecture, CiTarget, ExecutionOs, ExternalId, GitlabConnectionId, ResourceRequest,
        RuntimeKind,
        ids::{BootstrapReference, PreparedEnvironmentId, ProfileId, Revision},
        protocol::{
            agent::{
                AgentOperation, PrepareEnvironment, PreparedWorkload, RunnerMode, StartRunner,
            },
            primitives::{ImageReference, WireTimestamp},
        },
    },
    provisioning::GITLAB_READY_MARKER,
};
use gridops_host_agent::{
    docker::DockerRuntime,
    helper::{Bootstrap, HelperRequest, HelperResponse, RuntimeHelper as _},
};
use serde_json::{Value, json};

const IMAGE: &str = "registry.example/runner:ci";
const ENVIRONMENT: &str = "5b0c7d1e-0000-4000-8000-000000000394";
const LABEL: &str = "io.gridops.fleet.environment";
/// The runner's memory limit and the size of its `/tmp`, as the server sends them.
const MEMORY_MIB: u64 = 4096;
const TMP_MIB: u64 = 1024;

/// Records `docker create`'s arguments (NUL-separated) in `create-args`. The container it creates
/// runs as soon as it is started, and says a GitLab runner is ready.
const STAND_IN: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
case "$1" in
  version) echo linux/amd64 ;;
  info) echo stand-in-engine ;;
  create)
    printf '%s\0' "$@" > "$d/create-args"
    echo c0ffee ;;
  start)
    IFS= read -r _
    touch "$d/started"
    exec sleep 30 ;;
  inspect)
    [ -f "$d/create-args" ] || { echo "Error: No such object: $4" >&2; exit 1; }
    [ -f "$d/started" ] && running=true status=running || { running=false; status=created; }
    case "$3" in
      *State.Running*) echo "$running" ;;
      *State.ExitCode*) echo "$status 0" ;;
      *) echo c0ffee ;;
    esac ;;
  logs) cat "$d/marker" ;;
  rm) echo c0ffee ;;
  *) echo "stand-in docker: unsupported: $*" >&2; exit 2 ;;
esac
"#;

/// Where a test is running.
enum Run {
    /// In the rerun, with the stand-in in this folder first on `PATH`.
    StandIn(PathBuf),
    /// In the test itself, after its rerun passed. The folder still has what the rerun recorded.
    Done(tempfile::TempDir),
}

fn with_stand_in(test: &str) -> Result<Run> {
    if let Some(directory) = std::env::var_os("STAND_IN_TMP_DOCKER") {
        return Ok(Run::StandIn(directory.into()));
    }
    let directory = tempfile::Builder::new()
        .prefix("gridops-tmp-docker-")
        .tempdir()?;
    let script = directory.path().join("docker");
    fs::write(&script, STAND_IN)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    fs::write(
        directory.path().join("marker"),
        format!("{GITLAB_READY_MARKER}\n"),
    )?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture", "--include-ignored"])
        .env(
            "PATH",
            format!("{}:{}", directory.path().display(), std::env::var("PATH")?),
        )
        .env("STAND_IN_TMP_DOCKER", directory.path())
        .output()?;
    ensure!(
        output.status.success(),
        "{test} failed with the stand-in Docker\n--- stdout\n{}\n--- stderr\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(Run::Done(directory))
}

/// A kind of runner container: whose jobs it runs, how, and its registration material.
struct Runner {
    name: &'static str,
    target: CiTarget,
    mode: RunnerMode,
    socket: bool,
    material: Value,
}

fn runners() -> Result<[Runner; 3]> {
    let token = "fake-registration-token";
    let github = CiTarget::GithubRepository {
        installation_id: ExternalId::new(1)?,
        repository_id: ExternalId::new(1)?,
    };
    Ok([
        Runner {
            name: "GitHub, one job",
            target: github.clone(),
            mode: RunnerMode::Ephemeral,
            socket: false,
            material: json!({"kind": "github_jit", "jit_config": token}),
        },
        Runner {
            name: "GitHub, persistent",
            target: github,
            mode: RunnerMode::Persistent,
            socket: false,
            material: json!({
                "kind": "github_registration", "token": token,
                "url": "https://github.com/example/repository", "name": "runner-1",
                "labels": ["linux"], "group": null,
            }),
        },
        Runner {
            name: "GitLab",
            target: CiTarget::GitlabProject {
                connection_id: GitlabConnectionId::new("gitlab-connection-1")?,
                project_id: ExternalId::new(42)?,
            },
            mode: RunnerMode::Ephemeral,
            // GitLab's Docker executor needs the host's daemon.
            socket: true,
            material: json!({
                "kind": "gitlab_runner", "token": token,
                "url": "https://gitlab.example.com", "wait_timeout_seconds": 600,
            }),
        },
    ])
}

/// Starts `runner` against the stand-in in `directory` and answers the whole `docker create`
/// command line. `tmp_mib` is the setting as the server sends it; `None` leaves it out.
async fn created_with(
    directory: &Path,
    runner: &Runner,
    tmp_mib: Option<u64>,
) -> Result<Vec<String>> {
    for left in ["create-args", "started"] {
        let _ = fs::remove_file(directory.join(left));
    }
    let mut configuration = json!({"requires_docker_socket": runner.socket});
    if let Some(mib) = tmp_mib {
        configuration["in_memory_tmp_mib"] = json!(mib);
    }
    let prepared = PrepareEnvironment {
        execution_profile_id: ProfileId::try_new(uuid::Uuid::new_v4())?,
        profile_revision: Revision::new(1)?,
        workload: PreparedWorkload::CiRunner,
        target: runner.target.clone(),
        runtime_kind: RuntimeKind::Docker,
        execution_os: ExecutionOs::Linux,
        architecture: Architecture::X64,
        mode: runner.mode,
        image: ImageReference::try_from(IMAGE.to_owned())?,
        labels: Vec::new(),
        configuration: serde_json::from_value(configuration)
            .context("the agent refuses the in-memory /tmp setting")?,
        resource_request: ResourceRequest::new(2_000, MEMORY_MIB, 0)?,
        allocation_ids: Vec::new(),
    };
    let environment: PreparedEnvironmentId = ENVIRONMENT.parse()?;
    let start = StartRunner {
        prepared_environment_id: environment,
        execution_profile_id: prepared.execution_profile_id,
        profile_revision: prepared.profile_revision,
        bootstrap_reference: BootstrapReference::try_new(uuid::Uuid::new_v4())?,
        bootstrap_expires_at: WireTimestamp::from_millis(gridops_core::now_millis())?,
        resource_request: prepared.resource_request,
        allocation_ids: Vec::new(),
    };
    let response = DockerRuntime::new(None, Some("/var/run/docker.sock".to_owned()))
        .call(HelperRequest {
            environment_id: Some(environment),
            docker_socket: runner.socket,
            prepared: Some(prepared),
            bootstrap: Some(Bootstrap(runner.material.to_string())),
            operation: AgentOperation::StartRunner(start),
        })
        .await;
    ensure!(
        matches!(response, HelperResponse::Succeeded { .. }),
        "{}: the runner did not start: {response:?}",
        runner.name
    );
    recorded(directory)
}

/// The arguments the stand-in recorded, empty ones included.
fn recorded(directory: &Path) -> Result<Vec<String>> {
    let bytes = fs::read(directory.join("create-args")).context("no container was created")?;
    let text = String::from_utf8(bytes)?;
    Ok(text
        .strip_suffix('\0')
        .context("NUL-terminated arguments")?
        .split('\0')
        .map(str::to_owned)
        .collect())
}

/// What every runner container was created with before #394, up to its volumes, environment and
/// command, for a runner of 2 CPUs and 4096 MiB. Copied from `create_args` before the change.
fn arguments_before_394() -> Vec<String> {
    let label = format!("{LABEL}={ENVIRONMENT}");
    let name = format!("gridops-{ENVIRONMENT}");
    [
        "create",
        "-i",
        "--name",
        &name,
        "--label",
        &label,
        "--cpus",
        "2.000",
        "--memory",
        "4096m",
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
    .to_vec()
}

/// What follows [`arguments_before_394`] up to the image, for `runner`.
fn volumes_and_environment_before_394(runner: &Runner) -> Vec<String> {
    let given: &[&str] = match (&runner.target, runner.mode) {
        (CiTarget::GitlabProject { .. }, _) => &["-v", "/var/run/docker.sock:/var/run/docker.sock"],
        (_, RunnerMode::Ephemeral) => &["-e", "RUNNER_ALLOW_RUNASROOT=1"],
        (_, RunnerMode::Persistent) => &[
            "-e",
            "GRIDOPS_REGISTRATION_URL=https://github.com/example/repository",
            "-e",
            "GRIDOPS_RUNNER_NAME=runner-1",
            "-e",
            "GRIDOPS_RUNNER_LABELS=linux",
            "-e",
            "GRIDOPS_RUNNER_GROUP=",
            "-e",
            "RUNNER_ALLOW_RUNASROOT=1",
        ],
    };
    let mut args: Vec<String> = given.iter().map(ToString::to_string).collect();
    if runner.target.is_gitlab() {
        for variable in
            gridops_core::provisioning::gitlab_runner_env("https://gitlab.example.com", 600)
        {
            args.extend(["-e".to_owned(), variable]);
        }
    }
    args
}

/// `args` without its `--tmpfs`, and that option's value. Fails unless there is exactly one,
/// before the image, where Docker still reads options.
fn without_tmpfs(args: &[String]) -> Result<(Vec<String>, String)> {
    let at: Vec<usize> = (0..args.len())
        .filter(|&index| args[index] == "--tmpfs")
        .collect();
    let image = args
        .iter()
        .position(|arg| arg == IMAGE)
        .context("the image")?;
    ensure!(
        at.len() == 1 && at[0] + 1 < image,
        "expected one --tmpfs before the image: {args:?}"
    );
    let mut rest = args.to_vec();
    let value = rest.drain(at[0]..at[0] + 2).nth(1).context("its value")?;
    Ok((rest, value))
}

/// Acceptance: off, the arguments are byte for byte what they were; on, one capped, executable
/// `--tmpfs` for `/tmp` is added and nothing else changes, for every kind of runner.
#[tokio::test]
async fn the_option_adds_one_capped_tmp_and_without_it_nothing_changes() -> Result<()> {
    let Run::StandIn(directory) =
        with_stand_in("the_option_adds_one_capped_tmp_and_without_it_nothing_changes")?
    else {
        return Ok(());
    };
    let mut without = Vec::new();
    for runner in runners()? {
        let off = created_with(&directory, &runner, None).await?;
        let mut expected = arguments_before_394();
        expected.extend(volumes_and_environment_before_394(&runner));
        expected.extend([IMAGE.to_owned(), "/bin/bash".to_owned()]);
        // The last two are bash's flag and the runner's script.
        let command = off.len().saturating_sub(2);
        assert_eq!(
            off[..command],
            expected[..],
            "{}: the arguments without the option changed",
            runner.name
        );
        without.push((runner, off));
    }
    for (runner, off) in without {
        let on = created_with(&directory, &runner, Some(TMP_MIB)).await?;
        let (rest, tmpfs) = without_tmpfs(&on)?;
        assert_eq!(
            rest, off,
            "{}: the option changed something else",
            runner.name
        );
        let options = tmpfs
            .strip_prefix("/tmp:")
            .with_context(|| format!("{}: not /tmp: {tmpfs}", runner.name))?;
        let mut options: Vec<&str> = options.split(',').collect();
        options.sort_unstable();
        assert_eq!(
            options,
            ["exec", "mode=1777", "nodev", "nosuid", "rw", "size=1024m"],
            "{}: {tmpfs}",
            runner.name
        );
    }
    Ok(())
}

/// The mixed-fleet half the agent owns: its ready Docker backend says it can keep `/tmp` in
/// memory, which is what lets the server send the setting.
#[tokio::test]
async fn the_docker_backend_declares_that_it_can_keep_tmp_in_memory() -> Result<()> {
    let Run::StandIn(_) =
        with_stand_in("the_docker_backend_declares_that_it_can_keep_tmp_in_memory")?
    else {
        return Ok(());
    };
    let backends = serde_json::to_value(DockerRuntime::new(None, None).backends().await)?;
    assert_eq!(backends[0]["readiness"], "ready", "{backends}");
    assert_eq!(
        backends[0]["capabilities"]["in_memory_tmp"], true,
        "{backends}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// On a real Docker daemon
// ---------------------------------------------------------------------------------------------

/// Removes the test's own container, whatever happened to it.
struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

/// What a job may expect of `/tmp`, then a write past its cap. Every line is one fact.
const JOB: &str = r#"
echo "mode=$(stat -c %a /tmp)"
echo "mount=$(grep ' /tmp ' /proc/mounts)"
cp /bin/true /tmp/program && /tmp/program && echo program=ran
dd if=/dev/zero of=/tmp/fill bs=1M count=1100 2>&1 | grep -o 'No space left on device'
echo "kills=$(sed -n 's/^oom_kill //p' /sys/fs/cgroup/memory.events)"
rm /tmp/fill
echo job=still-running
"#;

/// Acceptance: a full `/tmp` gives ENOSPC, not an OOM kill. The agent's own `docker create`
/// arguments, on a real daemon, with the job above in place of the runner. The container has its
/// own name and label (never the runner label an agent on this machine would act on), no network,
/// and is removed. Needs Docker, 1 GiB of free memory, cgroup v2, and `GRIDOPS_TMP_TEST_IMAGE`
/// (default `debian:bookworm-slim`) already pulled: `cargo test -- --ignored`.
#[tokio::test]
#[ignore = "needs a real Docker daemon and a local Debian image"]
async fn a_job_that_fills_tmp_gets_no_space_left_and_is_not_killed() -> Result<()> {
    let test = "a_job_that_fills_tmp_gets_no_space_left_and_is_not_killed";
    let directory = match with_stand_in(test)? {
        Run::StandIn(directory) => {
            let [runner, ..] = runners()?;
            created_with(&directory, &runner, Some(TMP_MIB)).await?;
            return Ok(());
        }
        Run::Done(directory) => directory,
    };
    let recorded = recorded(directory.path())?;
    // Never fill a disk: without the tmpfs there is nothing to prove.
    without_tmpfs(&recorded)?;

    let name = format!("gridops-tmp-test-{}", uuid::Uuid::new_v4());
    let image = std::env::var("GRIDOPS_TMP_TEST_IMAGE")
        .unwrap_or_else(|_| "debian:bookworm-slim".to_owned());
    let options = recorded
        .iter()
        .position(|arg| arg == IMAGE)
        .context("the image")?;
    let mut args: Vec<String> = recorded[..options]
        .iter()
        .map(|arg| {
            if arg.starts_with(LABEL) {
                "io.gridops.test=in-memory-tmp".to_owned()
            } else if arg.ends_with(ENVIRONMENT) {
                name.clone()
            } else {
                arg.clone()
            }
        })
        .collect();
    ensure!(
        !args.iter().any(|arg| arg.contains(ENVIRONMENT)),
        "the container would look like a runner: {args:?}"
    );
    args.extend(
        [
            "--pull=never",
            "--network",
            "none",
            &image,
            "/bin/bash",
            "-c",
            JOB,
        ]
        .map(str::to_owned),
    );
    let container = Container(name);
    docker(&args)?;
    let ran = docker(&["start".into(), "--attach".into(), container.0.clone()])?;
    let output = String::from_utf8_lossy(&ran.stdout).into_owned();
    let state = docker(&[
        "inspect".into(),
        "-f".into(),
        "{{.State.OOMKilled}} {{.State.ExitCode}}".into(),
        container.0.clone(),
    ])?;

    let lines: Vec<&str> = output.lines().collect();
    for fact in [
        "mode=1777",
        "program=ran",
        "No space left on device",
        "kills=0",
        "job=still-running",
    ] {
        ensure!(lines.contains(&fact), "missing {fact:?} in:\n{output}");
    }
    let mount = lines
        .iter()
        .find_map(|line| line.strip_prefix("mount=tmpfs /tmp tmpfs "))
        .with_context(|| format!("/tmp is not in memory:\n{output}"))?;
    let flags: Vec<&str> = mount
        .split([',', ' '])
        .filter(|flag| ["nosuid", "nodev", "noexec", "size=1048576k"].contains(flag))
        .collect();
    assert_eq!(flags, ["nosuid", "nodev", "size=1048576k"], "{mount}");
    assert_eq!(String::from_utf8_lossy(&state.stdout).trim(), "false 0");
    Ok(())
}

fn docker(args: &[String]) -> Result<Output> {
    let output = Command::new("docker").args(args).output()?;
    ensure!(
        output.status.success(),
        "docker {args:?}: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
    Ok(output)
}
