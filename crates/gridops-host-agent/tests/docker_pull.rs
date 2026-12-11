//! When a prepare pulls its runner image (#318, design item 4). Every prepare
//! used to run `docker pull` first; over the lossy host's link to Harbor that took 9 to
//! 56 s, and the start queued behind it expired. A prepare now pulls only
//! when the registry has a different image under the tag, and a registry it
//! can't reach no longer holds it up while the image is here.
//!
//! Driven against a stand-in `docker` CLI that plays one image,
//! `registry.example/runner`, with its state in files beside it: `local`
//! (the digest of the copy here, absent while there is none), `remote` (the
//! digest the registry has under the tag) and `registry` (`down` while it
//! can't be reached: every call that would ask it hangs, as a dropped link
//! does). It records `calls` and every `pulled` reference, and a pull makes
//! the registry's image the local one. It answers the local digest through
//! `docker image inspect` (`RepoDigests`) and the registry's through
//! `docker manifest inspect -v` or `docker buildx imagetools inspect`,
//! whichever the runtime uses, so these tests pin what the prepare does, not
//! which `docker` calls it makes. A call or template it can't answer is
//! written to `unsupported` and shown on failure.

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use gridops_core::fleet::{
    Architecture, CiTarget, ExecutionOs, ExternalId, ResourceRequest, RuntimeKind,
    ids::{PreparedEnvironmentId, ProfileId, Revision},
    protocol::{
        agent::{
            AgentOperation, ExecutionConfiguration, PrepareEnvironment, PreparedWorkload,
            RunnerMode,
        },
        primitives::ImageReference,
    },
};
use gridops_host_agent::{
    docker::DockerRuntime,
    helper::{HelperRequest, HelperResponse, RuntimeHelper},
};

const REPOSITORY: &str = "registry.example/runner";
/// The tag the pool runs, which a rebuilt CI image moves.
const TAGGED: &str = "registry.example/runner:ci";
const LOCAL: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
const NEWER: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
/// A prepare must answer within this long when the registry can't be
/// reached and the image is here: the scale of the 30 s start a slow prepare
/// starves, not the ten minutes a `docker` call may take.
const UNREACHABLE_LIMIT: Duration = Duration::from_secs(30);

const STAND_IN: &str = r#"#!/usr/bin/env bash
d=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "$*" >> "$d/calls"
repo=registry.example/runner
image_id=3333333333333333333333333333333333333333333333333333333333333333
remote=$(cat "$d/remote" 2>/dev/null)
here=$(cat "$d/local" 2>/dev/null)

unsupported() {
  printf '%s\n' "$*" >> "$d/unsupported"
  echo "stand-in docker: unsupported: $*" >&2
  exit 2
}
# A registry that can't be reached: the call hangs until it is killed.
registry() { [ "$(cat "$d/registry" 2>/dev/null)" = down ] && exec sleep 120; return 0; }
# The template given with --format or -f, if any.
template() {
  local prev=
  for a in "$@"; do
    case "$prev" in --format|-f) printf '%s' "$a"; return ;; esac
    case "$a" in --format=*) printf '%s' "${a#--format=}"; return ;; esac
    prev=$a
  done
}
# Whether the reference names the copy here: the tag, or its digest.
present() {
  [ -n "$here" ] || return 1
  case "$1" in *@sha256:*) [ "${1#*@}" = "$here" ] ;; *) return 0 ;; esac
}
image_inspect() {
  local ref=${!#} t
  present "$ref" || { echo "Error: No such image: $ref" >&2; exit 1; }
  t=$(template "$@")
  case "$t" in
    '') printf '[{"Id":"sha256:%s","RepoTags":["%s:ci"],"RepoDigests":["%s@%s"]}]\n' "$image_id" "$repo" "$repo" "$here" ;;
    *json*RepoDigests*) printf '["%s@%s"]\n' "$repo" "$here" ;;
    *index*RepoDigests*|*range*RepoDigests*) printf '%s@%s\n' "$repo" "$here" ;;
    *RepoDigests*) printf '[%s@%s]\n' "$repo" "$here" ;;
    *.Id*) printf 'sha256:%s\n' "$image_id" ;;
    *) unsupported "image inspect template $t" ;;
  esac
}
pull() {
  local ref=${!#}
  registry
  printf '%s\n' "$ref" >> "$d/pulled"
  printf '%s' "$remote" > "$d/local"
  printf 'ci: Pulling from runner\nDigest: %s\nStatus: Downloaded newer image for %s\n%s\n' "$remote" "$ref" "$ref"
}

cmd=$1; shift
case "$cmd" in
  image)
    sub=$1; shift
    case "$sub" in
      inspect) image_inspect "$@" ;;
      pull) pull "$@" ;;
      *) unsupported "image $sub $*" ;;
    esac ;;
  inspect) image_inspect "$@" ;;
  pull) pull "$@" ;;
  manifest)
    [ "$1" = inspect ] || unsupported "manifest $*"
    shift
    registry
    verbose=false
    for a in "$@"; do case "$a" in -v|--verbose) verbose=true ;; esac; done
    if $verbose; then
      printf '{"Ref":"%s","Descriptor":{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"%s","size":1609,"platform":{"architecture":"amd64","os":"linux"}},"SchemaV2Manifest":{"schemaVersion":2}}\n' "${!#}" "$remote"
    else
      printf '{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{"digest":"sha256:%s"}}\n' "$image_id"
    fi ;;
  buildx)
    [ "$1 $2" = "imagetools inspect" ] || unsupported "buildx $*"
    shift 2
    registry
    for a in "$@"; do [ "$a" = --raw ] && unsupported "buildx imagetools inspect $*"; done
    t=$(template "$@")
    case "$t" in
      '') printf 'Name:      %s\nMediaType: application/vnd.oci.image.manifest.v1+json\nDigest:    %s\n' "${!#}" "$remote" ;;
      *json*Manifest*) printf '{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"%s","size":1609}\n' "$remote" ;;
      *Digest*) printf '%s\n' "$remote" ;;
      *) unsupported "imagetools template $t" ;;
    esac ;;
  version) echo 27.3.1 ;;
  *) unsupported "$cmd $*" ;;
esac
"#;

/// In the rerun with the stand-in first on PATH: its directory, set up by
/// `setup`. Otherwise reruns this binary's test `test` that way and answers
/// `None`.
fn stand_in(test: &str) -> Result<Option<PathBuf>> {
    if let Some(directory) = std::env::var_os("STAND_IN_PULL_DOCKER") {
        return Ok(Some(PathBuf::from(directory)));
    }
    // The runtime runs `docker` from PATH, which a test can't change for its
    // own process, so it reruns itself with the stand-in first.
    let directory =
        std::env::temp_dir().join(format!("gridops-pull-docker-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&directory)?;
    let script = directory.join("docker");
    fs::write(&script, STAND_IN)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture"])
        .env(
            "PATH",
            format!("{}:{}", directory.display(), std::env::var("PATH")?),
        )
        .env("STAND_IN_PULL_DOCKER", &directory)
        .output()?;
    let calls = fs::read_to_string(directory.join("calls")).unwrap_or_default();
    let unsupported = fs::read_to_string(directory.join("unsupported")).unwrap_or_default();
    fs::remove_dir_all(&directory)?;
    ensure!(
        output.status.success(),
        "{test} failed with the stand-in Docker\n--- stdout\n{}\n--- stderr\n{}\n--- docker calls\n{calls}\n--- calls the stand-in could not answer\n{unsupported}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(None)
}

/// The image here (`local`, or none), the registry's (`remote`) and whether
/// the registry can be reached.
fn images(directory: &Path, local: Option<&str>, remote: &str, reachable: bool) -> Result<()> {
    match local {
        Some(digest) => fs::write(directory.join("local"), digest)?,
        None => {
            let _ = fs::remove_file(directory.join("local"));
        }
    }
    fs::write(directory.join("remote"), remote)?;
    fs::write(
        directory.join("registry"),
        if reachable { "up" } else { "down" },
    )?;
    Ok(())
}

/// Every reference pulled, in order.
fn pulled(directory: &Path) -> Vec<String> {
    fs::read_to_string(directory.join("pulled"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A GitHub runner's prepare of `image`, without the Docker socket, so the
/// prepare does nothing but make the image ready.
fn prepare(image: &str) -> Result<HelperRequest> {
    let prepared = PrepareEnvironment {
        execution_profile_id: ProfileId::try_new(uuid::Uuid::new_v4())?,
        profile_revision: Revision::new(1)?,
        workload: PreparedWorkload::CiRunner,
        target: CiTarget::GithubRepository {
            installation_id: ExternalId::new(1)?,
            repository_id: ExternalId::new(1)?,
        },
        runtime_kind: RuntimeKind::Docker,
        execution_os: ExecutionOs::Linux,
        architecture: Architecture::X64,
        mode: RunnerMode::Ephemeral,
        image: ImageReference::try_from(image.to_owned())?,
        labels: Vec::new(),
        configuration: ExecutionConfiguration::default(),
        resource_request: ResourceRequest::new(1_000, 1_024, 0)?,
        allocation_ids: Vec::new(),
    };
    Ok(HelperRequest {
        environment_id: Some(PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?),
        docker_socket: false,
        prepared: None,
        bootstrap: None,
        operation: AgentOperation::PrepareEnvironment(prepared),
    })
}

/// Runs the prepare, giving up after `limit`; answers how it ended and how
/// long it took.
async fn run(image: &str, limit: Duration) -> Result<(HelperResponse, Duration)> {
    let runtime = DockerRuntime::new(None, None);
    let started = Instant::now();
    let response = tokio::time::timeout(limit, runtime.call(prepare(image)?))
        .await
        .with_context(|| format!("the prepare took longer than {limit:?}"))?;
    Ok((response, started.elapsed()))
}

/// The copy here is the registry's image under the tag, so the prepare
/// pulls nothing.
#[tokio::test]
async fn a_prepare_pulls_nothing_when_the_image_here_is_the_registrys() -> Result<()> {
    let Some(directory) = stand_in("a_prepare_pulls_nothing_when_the_image_here_is_the_registrys")?
    else {
        return Ok(());
    };
    images(&directory, Some(LOCAL), LOCAL, true)?;
    let (response, _) = run(TAGGED, Duration::from_mins(2)).await?;
    ensure!(
        matches!(response, HelperResponse::Succeeded { .. }),
        "{response:?}"
    );
    let pulled = pulled(&directory);
    ensure!(
        pulled.is_empty(),
        "nothing to pull, yet it pulled {pulled:?}"
    );
    Ok(())
}

/// The tag moved (a rebuilt CI image), so the prepare pulls it, and the
/// runner gets the new image.
#[tokio::test]
async fn a_prepare_pulls_a_tag_the_registry_has_moved() -> Result<()> {
    let Some(directory) = stand_in("a_prepare_pulls_a_tag_the_registry_has_moved")? else {
        return Ok(());
    };
    images(&directory, Some(LOCAL), NEWER, true)?;
    let (response, _) = run(TAGGED, Duration::from_mins(2)).await?;
    ensure!(
        matches!(response, HelperResponse::Succeeded { .. }),
        "{response:?}"
    );
    ensure!(
        pulled(&directory) == [TAGGED],
        "pulled {:?}",
        pulled(&directory)
    );
    ensure!(fs::read_to_string(directory.join("local"))? == NEWER);
    Ok(())
}

/// The registry can't be reached (every call to it hangs) and the image is
/// here: the copy here serves, and the prepare answers within
/// [`UNREACHABLE_LIMIT`] instead of waiting out the pull.
#[tokio::test]
async fn with_the_registry_unreachable_the_image_here_serves_within_the_time_limit() -> Result<()> {
    let Some(directory) =
        stand_in("with_the_registry_unreachable_the_image_here_serves_within_the_time_limit")?
    else {
        return Ok(());
    };
    images(&directory, Some(LOCAL), NEWER, false)?;
    let (response, took) = run(TAGGED, UNREACHABLE_LIMIT).await?;
    ensure!(
        matches!(response, HelperResponse::Succeeded { .. }),
        "{response:?} after {took:?}"
    );
    ensure!(fs::read_to_string(directory.join("local"))? == LOCAL);
    Ok(())
}

/// An image named by its digest can never move, so one that is here is
/// never pulled, and the prepare answers with the registry out of reach.
#[tokio::test]
async fn an_image_pinned_by_digest_that_is_here_is_never_pulled() -> Result<()> {
    let Some(directory) = stand_in("an_image_pinned_by_digest_that_is_here_is_never_pulled")?
    else {
        return Ok(());
    };
    images(&directory, Some(LOCAL), LOCAL, false)?;
    let pinned = format!("{REPOSITORY}@{LOCAL}");
    let (response, took) = run(&pinned, UNREACHABLE_LIMIT).await?;
    ensure!(
        matches!(response, HelperResponse::Succeeded { .. }),
        "{response:?} after {took:?}"
    );
    ensure!(
        pulled(&directory).is_empty(),
        "pulled {:?}",
        pulled(&directory)
    );
    Ok(())
}
