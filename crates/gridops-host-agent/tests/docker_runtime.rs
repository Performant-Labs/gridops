//! Drives the Docker runtime against a stand-in `docker` CLI, to pin down
//! what it reports about a runner when Docker itself can't answer.

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, process::Command};

use anyhow::{Context as _, Result, ensure};
use gridops_core::fleet::{
    Architecture, CiTarget, ExecutionOs, ExternalId, ResourceRequest, RuntimeKind,
    ids::{BootstrapReference, PreparedEnvironmentId, ProfileId, Revision},
    protocol::{
        agent::{
            AgentOperation, ExecutionConfiguration, PrepareEnvironment, PreparedWorkload,
            RunnerMode, StartRunner,
        },
        outcomes::FailureCode,
        primitives::{ImageReference, WireTimestamp},
    },
};
use gridops_host_agent::{
    docker::DockerRuntime,
    git_cache,
    helper::{Bootstrap, HelperRequest, HelperResponse, RuntimeHelper},
};
use serde_json::json;

/// Answers `docker inspect` as Docker would in the state named by the
/// `state` file beside it; `$3` is the `-f` template, if any.
const STAND_IN: &str = r#"#!/bin/sh
case "$(cat "$(dirname "$0")/state")" in
  running) running=true ;;
  exited) running=false ;;
  gone) echo 'Error: No such object: runner' >&2; exit 1 ;;
  *) echo 'Cannot connect to the Docker daemon. Is the docker daemon running?' >&2; exit 1 ;;
esac
case "$3" in
  *State.Running*Labels*) echo "$running environment" ;;
  *State.Running*) echo "$running" ;;
  *Labels*) echo environment ;;
  *) echo '[{}]' ;;
esac
"#;

#[tokio::test]
async fn a_runner_is_reported_gone_only_when_docker_says_so() -> Result<()> {
    let Some(directory) = std::env::var_os("STAND_IN_DOCKER") else {
        // The runtime runs `docker` from PATH, which a test can't change for
        // its own process, so it reruns itself with the stand-in first.
        let directory =
            std::env::temp_dir().join(format!("gridops-docker-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory)?;
        let script = directory.join("docker");
        fs::write(&script, STAND_IN)?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let status = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "a_runner_is_reported_gone_only_when_docker_says_so",
            ])
            .env(
                "PATH",
                format!("{}:{}", directory.display(), std::env::var("PATH")?),
            )
            .env("STAND_IN_DOCKER", &directory)
            .status()?;
        fs::remove_dir_all(&directory)?;
        ensure!(status.success(), "the run with the stand-in Docker failed");
        return Ok(());
    };
    let directory = Path::new(&directory);
    let runtime = DockerRuntime::new(None, None);
    let resource = serde_json::from_value(json!({"kind": "docker", "object_id": "runner"}))?;
    let request = |operation| HelperRequest {
        environment_id: None,
        docker_socket: false,
        prepared: None,
        bootstrap: None,
        operation,
    };
    let failed = |code, retryable| {
        Some(HelperResponse::Failed {
            code,
            retryable,
            diagnostic: None,
        })
    };
    for (state, inspect, cleanup) in [
        ("running", None, None),
        (
            "exited",
            failed(FailureCode::ResourceUnavailable, false),
            None,
        ),
        (
            "gone",
            failed(FailureCode::ResourceUnavailable, false),
            None,
        ),
        // Busy or restarting Docker: neither an exit nor proof of absence.
        (
            "unreachable",
            failed(FailureCode::Runtime, true),
            failed(FailureCode::Runtime, true),
        ),
    ] {
        fs::write(directory.join("state"), state)?;
        let inspected = runtime
            .call(request(AgentOperation::Inspect {
                expected_resource: Clone::clone(&resource),
            }))
            .await;
        match &inspect {
            None => ensure!(
                matches!(inspected, HelperResponse::Succeeded { .. }),
                "{state}: {inspected:?}"
            ),
            Some(expected) => ensure!(&inspected == expected, "{state}: {inspected:?}"),
        }
        if state == "gone" || state == "unreachable" {
            let cleaned = runtime
                .call(request(AgentOperation::Cleanup {
                    expected_resource: Clone::clone(&resource),
                }))
                .await;
            match &cleanup {
                None => ensure!(
                    matches!(cleaned, HelperResponse::Succeeded { .. }),
                    "{state} cleanup: {cleaned:?}"
                ),
                Some(expected) => ensure!(&cleaned == expected, "{state} cleanup: {cleaned:?}"),
            }
        }
    }
    Ok(())
}

/// Records every `docker create` invocation's arguments to a file beside
/// the stand-in, and answers `start`/`inspect` as a container that came up
/// cleanly, so `start()` runs to completion against it.
const CREATE_RECORDING_STAND_IN: &str = r#"#!/bin/sh
case "$1" in
  inspect)
    case "$3" in
      *Id*) echo 'Error: No such object: runner' >&2; exit 1 ;;
      *State.Running*) echo true ;;
      *State.ExitCode*) echo 0 ;;
      *) exit 1 ;;
    esac
    ;;
  create)
    shift
    echo "$@" >> "$(dirname "$0")/create-args"
    echo fake-container-id
    ;;
  start)
    cat >/dev/null
    ;;
  *) exit 1 ;;
esac
"#;

/// Guards against regressing any of the Docker runtime adjustments a GitHub
/// Actions runner image needs: `cap-drop ALL` alone leaves root unable to
/// `chown`/`chmod` as setup actions do, the image's own entrypoint (if any)
/// must be bypassed rather than left to run its env-var-driven registration
/// flow, that bypass must not assume `dumb-init` (GitHub's own image doesn't
/// ship it, so `--init` reaps zombies instead), and ephemeral containers
/// must invoke the run script relative to the image's own working directory,
/// not a `myoung34`-specific absolute path GitHub's own runner image lacks.
#[tokio::test]
async fn a_runner_container_is_created_with_the_flags_its_image_needs() -> Result<()> {
    let Some(_directory) = std::env::var_os("STAND_IN_DOCKER_CREATE") else {
        let directory =
            std::env::temp_dir().join(format!("gridops-docker-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory)?;
        let script = directory.join("docker");
        fs::write(&script, CREATE_RECORDING_STAND_IN)?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let status = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "a_runner_container_is_created_with_the_flags_its_image_needs",
            ])
            .env(
                "PATH",
                format!("{}:{}", directory.display(), std::env::var("PATH")?),
            )
            .env("STAND_IN_DOCKER_CREATE", &directory)
            .status()?;
        let recorded = fs::read_to_string(directory.join("create-args")).unwrap_or_default();
        fs::remove_dir_all(&directory)?;
        ensure!(status.success(), "the run with the stand-in Docker failed");
        ensure!(
            recorded.contains("--cap-add CHOWN")
                && recorded.contains("--cap-add DAC_OVERRIDE")
                && recorded.contains("--cap-add FOWNER")
                && recorded.contains("--cap-add SETUID")
                && recorded.contains("--cap-add SETGID"),
            "missing a capability restored on top of --cap-drop ALL: {recorded}"
        );
        ensure!(
            recorded.contains("--entrypoint ")
                && !recorded.contains("--entrypoint /usr/bin/dumb-init"),
            "the image's own entrypoint must be bypassed without assuming dumb-init: {recorded}"
        );
        ensure!(
            recorded.contains("--init"),
            "Docker's own init must reap the job's orphaned processes: {recorded}"
        );
        ensure!(
            recorded.contains("./run.sh") && !recorded.contains("/home/runner/run.sh"),
            "ephemeral mode must invoke run.sh relative to the image's own working \
             directory, not myoung34's absolute path: {recorded}"
        );
        // #126 item 4: a runner that does not share the socket gets none of the shared runner's
        // folders, cache mount or variables. (The runner script itself mentions
        // `GRIDOPS_RUNNER_ROOT`, so only what is passed with `-e` counts.)
        for shared_only in [
            "/var/lib/gridops-agent",
            "--mount",
            "-e RUNNER_TOOL_CACHE=",
            "-e AGENT_TOOLSDIRECTORY=",
            "-e GRIDOPS_RUNNER_ROOT=",
            "-e GRIDOPS_RUNNER_EXTERNALS=",
            "-e GRIDOPS_RUNNER_WORK=",
            // #297 AC1: a runtime without the Git cache configures no git and mounts no cache.
            "GIT_CONFIG",
            "gridops-git-cache",
        ] {
            ensure!(
                !recorded.contains(shared_only),
                "a runner without the socket got {shared_only}: {recorded}"
            );
        }
        return Ok(());
    };
    let runtime = DockerRuntime::new(None, None);
    let prepared_environment_id = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
    let execution_profile_id = ProfileId::try_new(uuid::Uuid::new_v4())?;
    let profile_revision = Revision::new(1)?;
    let prepared = PrepareEnvironment {
        execution_profile_id,
        profile_revision,
        workload: PreparedWorkload::CiRunner,
        target: CiTarget::GithubRepository {
            installation_id: ExternalId::new(1)?,
            repository_id: ExternalId::new(1)?,
        },
        runtime_kind: RuntimeKind::Docker,
        execution_os: ExecutionOs::Linux,
        architecture: Architecture::X64,
        mode: RunnerMode::Ephemeral,
        image: ImageReference::try_from("ghcr.io/actions/actions-runner:latest".to_owned())?,
        labels: Vec::new(),
        configuration: ExecutionConfiguration::default(),
        resource_request: ResourceRequest::new(1_000, 1_024, 0)?,
        allocation_ids: Vec::new(),
    };
    let start = StartRunner {
        prepared_environment_id,
        execution_profile_id,
        profile_revision,
        bootstrap_reference: BootstrapReference::try_new(uuid::Uuid::new_v4())?,
        bootstrap_expires_at: WireTimestamp::from_millis(gridops_core::now_millis())?,
        resource_request: prepared.resource_request,
        allocation_ids: Vec::new(),
    };
    let request = HelperRequest {
        environment_id: Some(prepared_environment_id),
        docker_socket: false,
        prepared: Some(prepared),
        bootstrap: Some(Bootstrap(
            json!({"kind": "github_jit", "jit_config": "jit-token"}).to_string(),
        )),
        operation: AgentOperation::StartRunner(start),
    };
    let response = runtime.call(request).await;
    ensure!(
        matches!(response, HelperResponse::Succeeded { .. }),
        "{response:?}"
    );
    Ok(())
}

/// Like [`CREATE_RECORDING_STAND_IN`], but keeps each `docker create`'s
/// arguments apart and whole: the n-th call's, NUL-separated, in `create-<n>`.
const CREATES_RECORDING_STAND_IN: &str = r#"#!/bin/sh
d=$(dirname "$0")
case "$1" in
  inspect)
    case "$3" in
      *Id*) echo 'Error: No such object: runner' >&2; exit 1 ;;
      *State.Running*) echo true ;;
      *State.ExitCode*) echo 0 ;;
      *) exit 1 ;;
    esac
    ;;
  create)
    shift
    n=$(ls "$d" | grep -c '^create-')
    printf '%s\0' "$@" > "$d/create-$n"
    echo fake-container-id
    ;;
  start)
    cat >/dev/null
    ;;
  *) exit 1 ;;
esac
"#;

/// Where the Git cache's CA certificate is in a runner container (#297).
const CONTAINER_CA: &str = "/etc/gridops-git-cache/ca.pem";

/// An ephemeral GitHub runner's Start, as the reconciler sends it.
fn github_start() -> Result<HelperRequest> {
    let prepared_environment_id = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
    let execution_profile_id = ProfileId::try_new(uuid::Uuid::new_v4())?;
    let profile_revision = Revision::new(1)?;
    let prepared = PrepareEnvironment {
        execution_profile_id,
        profile_revision,
        workload: PreparedWorkload::CiRunner,
        target: CiTarget::GithubRepository {
            installation_id: ExternalId::new(1)?,
            repository_id: ExternalId::new(1)?,
        },
        runtime_kind: RuntimeKind::Docker,
        execution_os: ExecutionOs::Linux,
        architecture: Architecture::X64,
        mode: RunnerMode::Ephemeral,
        image: ImageReference::try_from("ghcr.io/actions/actions-runner:latest".to_owned())?,
        labels: Vec::new(),
        configuration: ExecutionConfiguration::default(),
        resource_request: ResourceRequest::new(1_000, 1_024, 0)?,
        allocation_ids: Vec::new(),
    };
    let start = StartRunner {
        prepared_environment_id,
        execution_profile_id,
        profile_revision,
        bootstrap_reference: BootstrapReference::try_new(uuid::Uuid::new_v4())?,
        bootstrap_expires_at: WireTimestamp::from_millis(gridops_core::now_millis())?,
        resource_request: prepared.resource_request,
        allocation_ids: Vec::new(),
    };
    Ok(HelperRequest {
        environment_id: Some(prepared_environment_id),
        docker_socket: false,
        prepared: Some(prepared),
        bootstrap: Some(Bootstrap(
            json!({"kind": "github_jit", "jit_config": "jit-token"}).to_string(),
        )),
        operation: AgentOperation::StartRunner(start),
    })
}

/// The arguments of the stand-in's `n`-th `docker create`.
fn created(directory: &Path, n: usize) -> Result<Vec<String>> {
    Ok(fs::read(directory.join(format!("create-{n}")))?
        .split(|byte| *byte == 0)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect::<Vec<_>>()
        .split_last()
        .map(|(_, args)| args.to_vec())
        .unwrap_or_default())
}

/// #297 AC1 + AC2: the same Start, once by a runtime without the Git cache
/// and once by one with it. The cache adds exactly the git configuration that
/// sends `https://github.com/` through it (`GIT_CONFIG_*`, which the runner
/// passes on to job steps) and a read-only `--mount` of its CA certificate,
/// before the image; everything else is as it was. Never the CA key, never a
/// mirror.
#[tokio::test]
async fn a_github_runner_gets_the_git_cache_through_its_environment_and_only_the_ca_certificate()
-> Result<()> {
    const TEST: &str =
        "a_github_runner_gets_the_git_cache_through_its_environment_and_only_the_ca_certificate";
    let Some(directory) = std::env::var_os("STAND_IN_DOCKER_GIT_CACHE") else {
        let directory =
            std::env::temp_dir().join(format!("gridops-docker-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory)?;
        let script = directory.join("docker");
        fs::write(&script, CREATES_RECORDING_STAND_IN)?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let output = Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--nocapture"])
            .env(
                "PATH",
                format!("{}:{}", directory.display(), std::env::var("PATH")?),
            )
            .env("STAND_IN_DOCKER_GIT_CACHE", &directory)
            .output()?;
        fs::remove_dir_all(&directory)?;
        ensure!(
            output.status.success(),
            "the run with the stand-in Docker failed\n--- stdout\n{}\n--- stderr\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return Ok(());
    };
    let directory = Path::new(&directory);
    let state = directory.join("state");
    fs::create_dir(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    let root = state.join("git-cache");
    let cache =
        git_cache::start(git_cache::Config::new(root.clone(), "127.0.0.1:0".parse()?)).await?;
    let listen = cache.listen_addr();
    ensure!(
        listen.port() != 0,
        "the cache reports no bound port: {listen}"
    );

    let request = github_start()?;
    for runtime in [
        DockerRuntime::new(None, None),
        DockerRuntime::new(None, None).with_git_cache(cache.clone()),
    ] {
        let response = runtime.call(request.clone()).await;
        ensure!(
            matches!(response, HelperResponse::Succeeded { .. }),
            "{response:?}"
        );
    }
    let plain = created(directory, 0)?;
    let cached = created(directory, 1)?;
    let image = "ghcr.io/actions/actions-runner:latest";
    let image_at = cached
        .iter()
        .position(|arg| arg == image)
        .context(format!("no image in {cached:?}"))?;

    // Take out what the cache may add: its variables and its mounts.
    let mut rest = Vec::new();
    let mut variables = Vec::new();
    let mut mounts = Vec::new();
    let mut index = 0;
    while index < cached.len() {
        let flag = cached[index].as_str();
        let value = cached.get(index + 1).map(String::as_str);
        match (flag, value) {
            ("-e", Some(value)) if value.starts_with("GIT_CONFIG_") => {
                ensure!(
                    index < image_at,
                    "-e {value} comes after the image: {cached:?}"
                );
                variables.push(value.to_owned());
                index += 2;
            }
            ("--mount" | "-v" | "--volume", Some(value)) => {
                ensure!(
                    index < image_at,
                    "{flag} {value} comes after the image: {cached:?}"
                );
                mounts.push(format!("{flag} {value}"));
                index += 2;
            }
            _ => {
                rest.push(cached[index].clone());
                index += 1;
            }
        }
    }
    ensure!(
        rest == plain,
        "the cache changed more than its variables and its mount:\nwithout: {plain:?}\nwith:    {cached:?}"
    );

    let ca = root.join("ca.pem");
    ensure!(
        mounts
            == [format!(
                "--mount type=bind,source={},target={CONTAINER_CA},readonly",
                ca.display()
            )],
        "the runner must get the CA certificate, read-only, and nothing else: {mounts:?}"
    );

    let value = |name: &str| {
        variables
            .iter()
            .find_map(|variable| variable.strip_prefix(&format!("{name}=")))
            .map(str::to_owned)
    };
    ensure!(
        variables.len() == 5 && value("GIT_CONFIG_COUNT").as_deref() == Some("2"),
        "expected GIT_CONFIG_COUNT=2 and two keys and values: {variables:?}"
    );
    let mut configured = Vec::new();
    for n in 0..2 {
        let key = value(&format!("GIT_CONFIG_KEY_{n}"))
            .context(format!("no GIT_CONFIG_KEY_{n}: {variables:?}"))?;
        let setting = value(&format!("GIT_CONFIG_VALUE_{n}"))
            .context(format!("no GIT_CONFIG_VALUE_{n}: {variables:?}"))?;
        configured.push((key, setting));
    }
    configured.sort();
    ensure!(
        configured
            == [
                (
                    "http.https://github.com/.proxy".to_owned(),
                    format!("http://{listen}")
                ),
                (
                    "http.https://github.com/.sslCAInfo".to_owned(),
                    CONTAINER_CA.to_owned()
                ),
            ],
        "the git configuration does not send https://github.com/ through the cache: {configured:?}"
    );

    // What is mounted is the certificate, readable by a job's non-root user;
    // the key that signs for github.com stays with the agent user.
    let pem = fs::read_to_string(&ca)?;
    ensure!(
        pem.contains("BEGIN CERTIFICATE") && !pem.contains("PRIVATE KEY"),
        "{} is not just a certificate",
        ca.display()
    );
    let mode = fs::metadata(&ca)?.permissions().mode() & 0o777;
    ensure!(mode == 0o644, "the CA certificate is {mode:o}, not 644");
    let keys: Vec<_> = files_under(&root)?
        .into_iter()
        .filter(|file| {
            fs::read(file).is_ok_and(|bytes| {
                bytes
                    .windows(b"PRIVATE KEY".len())
                    .any(|window| window == b"PRIVATE KEY")
            })
        })
        .collect();
    ensure!(!keys.is_empty(), "no CA key under {}", root.display());
    for key in &keys {
        let mode = fs::metadata(key)?.permissions().mode() & 0o777;
        ensure!(mode == 0o600, "{} is {mode:o}, not 600", key.display());
        ensure!(
            !cached
                .iter()
                .any(|arg| arg.contains(&*key.to_string_lossy())),
            "the runner got the CA key {}: {cached:?}",
            key.display()
        );
    }
    ensure!(
        !cached.iter().any(|arg| arg.contains("mirrors")),
        "the runner got a mirror: {cached:?}"
    );
    Ok(())
}

/// Every regular file under `root`.
fn files_under(root: &Path) -> Result<Vec<std::path::PathBuf>> {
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
