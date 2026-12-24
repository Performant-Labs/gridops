//! Linux Docker execution through the local Docker CLI.
//!
//! Runs GitHub Actions and GitLab runner containers for fleet placements.
//! Containers are named and labelled after their prepared environment, so
//! every later operation targets exactly the object this agent created.
//! `GridOps` chooses the image: each platform names it. The runner's
//! registration material is written to the container's stdin and never
//! appears in its environment, arguments or `docker inspect`.

use std::{
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    task::{Context, Waker},
    time::{Duration, Instant},
};

use anyhow::Context as _;
use gridops_core::{
    fleet::{
        domain::{Architecture, RuntimeKind},
        ids::{DiagnosticId, PreparedEnvironmentId, UpstreamText},
        protocol::{
            agent::{
                AgentOperation, GitlabRunnerMaterial, LocalResourceIdentity, PrepareEnvironment,
                RunnerMode, StartRunner, StopMode,
            },
            inventory::ObservedBackend,
            outcomes::{
                DelayedStartExclusionClaim, DiagnosticCode, DiagnosticReference, FailureCode,
                LocalAbsenceClaim, SuccessEvidence,
            },
            primitives::WireTimestamp,
        },
    },
    provisioning::{
        GITLAB_EXIT_IDLE_EXPIRED, GITLAB_EXIT_REGISTRATION_REFUSED, GITLAB_READY_MARKER,
        GITLAB_START_READY_TIMEOUT_SECS, gitlab_runner_env, gitlab_runner_script,
        instrumented_runner_script, valid_gitlab_url,
    },
};
use serde::Deserialize;
use tokio::{io::AsyncWriteExt as _, process::Command};
use uuid::Uuid;

use crate::helper::{
    Bootstrap, ChildOutput, HelperRequest, HelperResponse, RunnerOutput, RuntimeHelper,
    StartRemains,
};
use crate::package_cache::{
    self, PackageCache,
    cargo::{self, Eviction},
    composer,
};
use crate::playwright_cache::{self as playwright, PlaywrightCache, Prefetch};
use crate::runner_cache::{self, RunnerCache};
use crate::tree::{is_direct_child, is_real_dir, link_out_of, remove_tree};
use crate::verified_tree::{self, PassSummary};

mod work_in_memory;
pub use work_in_memory::SETTING as WORK_IN_MEMORY_SETTING;
use work_in_memory::{Admission, CopiedWork, Folder, WorkInMemory, record_memory_peak};

const LABEL: &str = "io.gridops.fleet.environment";
/// Where the container that deletes the integrity pass's evictions sees the cache's `cargo/`.
const CARGO_DELETION_MOUNT_POINT: &str = "/c/cargo";
/// Where the throwaway container that deletes Composer evictions sees the Composer cache folder.
const COMPOSER_DELETION_MOUNT_POINT: &str = "/c/composer";
/// How many times, 3 s apart, an interrupted start waits for Docker to answer.
const DOCKER_WAIT_ATTEMPTS: u32 = 20;
/// How many times, 3 s apart, a cleanup by placement looks for its runner
/// (#331), each look taking at most [`DOCKER_CLEANUP_LOOKUP_LIMIT`]. The
/// agent runs one command at a time, and the cleanup has 55 s: one that
/// waited out Docker's start after a reboot would hold every other command
/// behind it. It answers unknown sooner, and the reconciler asks again a
/// minute later.
const DOCKER_CLEANUP_LOOKUP_ATTEMPTS: u32 = 3;
const DOCKER_CLEANUP_LOOKUP_LIMIT: Duration = Duration::from_secs(5);

pub struct DockerRuntime {
    network: Option<String>,
    socket: Option<String>,
    /// The last probe failure, so a change is logged once, not every probe.
    last_problem: std::sync::Mutex<Option<String>>,
    /// Held while an externals cache is filled and the stale ones swept, as
    /// `NativeRuntime` holds its `release_lock` while it stages a release.
    externals_lock: tokio::sync::Mutex<()>,
    /// The host package cache GitHub runners get (#298), when the agent has one.
    package_cache: Option<PackageCache>,
    /// The machine's Git cache (#297), which GitHub runners use when it is up.
    git_cache: Option<crate::git_cache::Handle>,
    /// The verified runner cache GitHub runners get (#299), when the agent has one.
    runner_cache: Option<RunnerCache>,
    /// The Playwright browser cache GitHub runners get (#304), when the agent has one.
    playwright_cache: Option<PlaywrightCache>,
    /// Where the runners that share the socket keep their folders.
    roots: SharedRoots,
    /// The pools whose runners keep their work folder in memory (#414).
    work_in_memory: WorkInMemory,
}

/// Registration material produced by the reconciler.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Material {
    GithubJit {
        jit_config: String,
    },
    GithubRegistration {
        token: String,
        url: String,
        name: String,
        labels: Vec<String>,
        group: Option<String>,
    },
}

impl DockerRuntime {
    /// `socket` is the host Docker socket path to share when a trusted
    /// profile asks for it.
    pub fn new(network: Option<String>, socket: Option<String>) -> Self {
        Self {
            network,
            socket,
            last_problem: std::sync::Mutex::new(None),
            externals_lock: tokio::sync::Mutex::new(()),
            package_cache: None,
            git_cache: None,
            runner_cache: None,
            playwright_cache: None,
            roots: SharedRoots::default(),
            work_in_memory: WorkInMemory::off(),
        }
    }

    /// `work/`, `runners/` and `externals/` under `root` instead of `/var/lib/gridops-agent`. For
    /// tests.
    #[must_use]
    pub fn with_shared_roots(mut self, root: &Path) -> Self {
        self.roots = SharedRoots {
            work: root.join("work"),
            runners: root.join("runners"),
            externals: root.join("externals"),
        };
        self
    }

    /// Sends the git of every GitHub runner this creates through `cache`
    /// while it is up. GitLab runners never use it.
    #[must_use]
    pub fn with_git_cache(mut self, cache: crate::git_cache::Handle) -> Self {
        self.git_cache = Some(cache);
        self
    }

    async fn prepare(
        &self,
        request: &HelperRequest,
        prepare: &PrepareEnvironment,
    ) -> HelperResponse {
        let Some(prepared_environment_id) = request.environment_id else {
            return failed(FailureCode::Configuration, false);
        };
        if prepare.runtime_kind != RuntimeKind::Docker {
            return failed(FailureCode::Unsupported, false);
        }
        // GitLab's Docker executor runs every job on the host's daemon, so a
        // GitLab profile that doesn't share the Docker socket can run none.
        if prepare.target.is_gitlab() && !prepare.configuration.requires_docker_socket {
            return failed(FailureCode::Configuration, false);
        }
        let image = String::from(prepare.image.clone());
        // Pulls only when the registry has another image under the tag, so a
        // tag that moved (`latest`, a rebuilt CI image) is picked up; the
        // copy already here serves if the registry can't be reached (#318).
        if !ensure_image(&image).await {
            return failed(FailureCode::Dependency, true);
        }
        // A GitHub runner sharing the socket runs from a runner root whose `externals` links to
        // this image's cache (#126). Filling it copies hundreds of MB, which only Prepare has the
        // time for: Start only checks it is there.
        if uses_externals_cache(request, prepare) {
            if let Err(refusal) = self
                .fill_externals_cache(&self.roots.externals, &image)
                .await
            {
                return refusal.answer();
            }
        }
        // The runner cache has no part here: Start mounts the tool store's units read-only (#365).
        if let Some(cache) = self
            .playwright_cache
            .as_ref()
            .filter(|_| !prepare.target.is_gitlab())
        {
            // The image is here now (`ensure_image`), so the prefetch may run in it (#335): an
            // agent that just started learns it at its first Prepare, not only at a Start. Nothing
            // is copied: Start mounts the store's browsers read-only (#357).
            cache.remember_image(&image);
        }
        succeeded(SuccessEvidence::PreparedEnvironment {
            prepared_environment_id,
        })
    }

    async fn start(&self, request: &HelperRequest) -> HelperResponse {
        let response = self.start_runner(request).await;
        if !matches!(response, HelperResponse::Succeeded { .. }) {
            self.remove_runner_tools_after_failed_start(request).await;
            self.remove_playwright_folder_after_failed_start(request)
                .await;
        }
        response
    }

    async fn start_runner(&self, request: &HelperRequest) -> HelperResponse {
        let (
            Some(environment),
            Some(prepared),
            Some(bootstrap),
            AgentOperation::StartRunner(start),
        ) = (
            request.environment_id,
            request.prepared.as_ref(),
            request.bootstrap.as_ref(),
            &request.operation,
        )
        else {
            return failed(FailureCode::Configuration, false);
        };
        let Bootstrap(material) = bootstrap;
        if prepared.target.is_gitlab() {
            return self
                .start_gitlab(request, environment, prepared, material, start)
                .await;
        }
        let Ok(material) = serde_json::from_str::<Material>(material) else {
            return failed(FailureCode::Configuration, false);
        };
        let name = format!("gridops-{environment}");
        // A retried start finds the container it already created.
        if let Ok(id) = docker(&["inspect", "-f", "{{.Id}}", &name]).await {
            return started(start, id);
        }
        let (secret, mut env) = match (&material, prepared.mode) {
            (Material::GithubJit { jit_config }, RunnerMode::Ephemeral) => {
                (jit_config.clone(), Vec::new())
            }
            (
                Material::GithubRegistration {
                    token,
                    url,
                    name,
                    labels,
                    group,
                },
                RunnerMode::Persistent,
            ) => (
                token.clone(),
                vec![
                    format!("GRIDOPS_REGISTRATION_URL={url}"),
                    format!("GRIDOPS_RUNNER_NAME={name}"),
                    format!("GRIDOPS_RUNNER_LABELS={}", labels.join(",")),
                    format!("GRIDOPS_RUNNER_GROUP={}", group.clone().unwrap_or_default()),
                ],
            ),
            _ => return failed(FailureCode::Configuration, false),
        };
        let shared = uses_externals_cache(request, prepared);
        // We bypass the runner image's own entrypoint below (which otherwise exports
        // this itself) because we run its registration/run scripts as root.
        env.push("RUNNER_ALLOW_RUNASROOT=1".into());
        let runner = NewRunner {
            name: &name,
            environment,
            prepared,
            shared,
            secret: &secret,
            env: &env,
        };
        // Only a runner sharing the socket has its work folder on the host (#414).
        let admission = shared
            .then(|| self.work_in_memory.admit(bootstrap, prepared))
            .flatten();
        let mut launched = self.launch(&runner, admission.as_ref()).await;
        if let (Some(admission), Err(NotLaunched::Failed(reason))) = (admission, &launched) {
            // Nothing of it is left, so the Start goes on as it would without the setting.
            admission.give_up(reason);
            launched = self.launch(&runner, None).await;
        }
        match launched {
            Ok(id) => started(start, id),
            Err(NotLaunched::Refused(refusal)) => refusal.answer(),
            Err(NotLaunched::Failed(_)) => failed(FailureCode::Runtime, true),
        }
    }

    /// Creates and starts the container of a GitHub `runner`, with its work folder in memory when
    /// it has an `admission`, and answers its id. A failure leaves no container, shared folder or
    /// folder in memory.
    async fn launch(
        &self,
        runner: &NewRunner<'_>,
        admission: Option<&Admission>,
    ) -> Result<String, NotLaunched> {
        let NewRunner {
            name,
            environment,
            prepared,
            shared,
            ..
        } = *runner;
        let mut args = self.create_args(name, environment, prepared);
        let mut image = String::from(prepared.image.clone());
        // Held until the runner runs, so the hourly check never empties the cache under it.
        let _package_cache = self.add_package_cache(&mut args, &image).await?;
        let mut folders = Vec::new();
        let mut in_memory = None;
        if shared {
            let Some(socket) = &self.socket else {
                return Err(NotLaunched::Refused(Refusal {
                    code: FailureCode::Permission,
                    retryable: false,
                    reason: format!(
                        "The runner {name} is to share the Docker socket, and the agent has none to share"
                    ),
                }));
            };
            // Jobs now drive the host's daemon, which resolves bind-mount paths on the host. Give
            // the runner a work folder, a runner root and its image's externals cache, each at the
            // same absolute path in both places (the server put the same work folder in the
            // runner's registration).
            let paths = self.roots.of(environment);
            let shared_runner = match admission {
                Some(admission) => {
                    args.extend(admission.swap_args());
                    let (runner, folder) =
                        shared_runner_in_memory(socket, &image, &paths, environment, admission)
                            .await?;
                    in_memory = Some(folder);
                    runner
                }
                None => shared_runner(socket, &image, &paths).await?,
            };
            args.extend(shared_runner.args);
            // The image the cache was checked for, not the tag, which may have moved.
            image = shared_runner.image_id;
            folders = shared_runner.folders;
        }
        // Only while the listener is up: git does not fall back when its proxy is unreachable.
        if let Some(cache) = self.git_cache.as_ref().filter(|cache| cache.is_up()) {
            args.extend(cache.runner_args());
        }
        // In a fixed order: the runner cache's lock, then the Playwright cache's. Both are held
        // shared until `docker start` has set up the store mounts they name.
        let runner_cache = match self
            .add_runner_cache(&mut args, environment, shared, in_memory.as_ref(), &image)
            .await
        {
            Ok(held) => held,
            Err(error) => {
                discard_launch(in_memory, &folders, &image).await;
                return Err(error);
            }
        };
        let playwright_cache = self
            .add_playwright_cache(&mut args, environment, &image)
            .await;
        for variable in runner.env {
            args.extend(["-e".into(), variable.clone()]);
        }
        let script = if in_memory.is_some() {
            in_memory_runner_script(prepared.mode)
        } else {
            github_runner_script(prepared.mode, shared)
        };
        args.extend([image.clone(), "/bin/bash".into(), "-lc".into(), script]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let id = match docker(&args).await {
            Ok(id) => id,
            Err(error) => {
                drop(playwright_cache);
                drop(runner_cache);
                // No container holds the folders, so no Cleanup could ever find them.
                discard_launch(in_memory, &folders, &image).await;
                return Err(NotLaunched::Failed(format!(
                    "Docker could not create the runner's container with it: {error:#}"
                )));
            }
        };
        let fed = feed_secret(&id, runner.secret).await;
        // Docker sets up the read-only mounts of the Playwright store's entries and of the tool
        // store's units at `docker start`, not at create: until then no eviction may move one
        // aside (#357, #365).
        drop(playwright_cache);
        drop(runner_cache);
        if let Err(error) = fed {
            // `-v`: the anonymous overlay volumes of the tool store's units go with it (#377).
            let _ = docker(&["rm", "-f", "-v", &id]).await;
            discard_launch(in_memory, &folders, &image).await;
            return Err(NotLaunched::Failed(format!(
                "the runner's container did not start with it: {error:#}"
            )));
        }
        if let Some(folder) = in_memory {
            folder.keep();
        }
        Ok(id)
    }

    /// `docker create` up to the volumes, environment and command: what every
    /// runner container gets, whatever its platform.
    fn create_args(
        &self,
        name: &str,
        environment: PreparedEnvironmentId,
        prepared: &PrepareEnvironment,
    ) -> Vec<String> {
        let resources = &prepared.resource_request;
        let mut args = vec![
            "create".to_owned(),
            "-i".into(),
            "--name".into(),
            name.to_owned(),
            "--label".into(),
            format!("{LABEL}={environment}"),
            "--cpus".into(),
            format!("{:.3}", f64::from(resources.cpu_millis()) / 1000.0),
            "--memory".into(),
            format!("{}m", resources.memory_mib()),
            "--pids-limit".into(),
            "4096".into(),
            "--cap-drop".into(),
            "ALL".into(),
            // Dropping ALL also strips root's usual exemption from capability checks, so
            // chown/chmod calls the runner's own setup actions make (e.g. actions/setup-node)
            // fail even as uid 0 without these restored explicitly.
            "--cap-add".into(),
            "CHOWN".into(),
            "--cap-add".into(),
            "DAC_OVERRIDE".into(),
            "--cap-add".into(),
            "FOWNER".into(),
            "--cap-add".into(),
            "SETUID".into(),
            "--cap-add".into(),
            "SETGID".into(),
            "--security-opt".into(),
            "no-new-privileges:true".into(),
            "--log-opt".into(),
            "max-size=20m".into(),
            // An empty entrypoint runs the Cmd below as given. myoung34/github-runner's
            // `/entrypoint.sh` would otherwise take it as arguments and first run a
            // registration from env vars GridOps never sets (bootstrap secrets are piped
            // over stdin instead), which fails before our Cmd runs. GitHub's own image has
            // no entrypoint, so this changes nothing there. gitlab/gitlab-runner's
            // `/entrypoint` would likewise hand the Cmd to gitlab-runner as its arguments.
            "--entrypoint".into(),
            String::new(),
            // Docker's own init reaps the job's orphaned processes, whatever the image
            // ships. dumb-init would do the same job, but GitHub's own image doesn't carry
            // that binary, so PID 1 duty falls to Docker's --init instead.
            "--init".into(),
        ];
        if let Some(network) = prepared
            .configuration
            .network
            .as_ref()
            .map(|network| network.as_str().to_owned())
            .or_else(|| self.network.clone())
        {
            args.extend(["--network".into(), network]);
        }
        // The size came with the command, which checked that it fits the memory
        // limit above. `exec`, because jobs run programs from `/tmp` (#394).
        if let Some(mib) = prepared.configuration.in_memory_tmp_mib {
            args.extend([
                "--tmpfs".into(),
                format!("/tmp:rw,nosuid,nodev,exec,mode=1777,size={mib}m"),
            ]);
        }
        args
    }

    /// The GitLab branch of Start: `gitlab-runner` with the shared GitLab
    /// runner script, the token on its stdin, then a bounded wait until the
    /// script says GitLab accepted the token or the container ends.
    async fn start_gitlab(
        &self,
        request: &HelperRequest,
        environment: PreparedEnvironmentId,
        prepared: &PrepareEnvironment,
        material: &str,
        start: &StartRunner,
    ) -> HelperResponse {
        let Ok(GitlabRunnerMaterial::GitlabRunner {
            token,
            url,
            wait_timeout_seconds,
        }) = serde_json::from_str::<GitlabRunnerMaterial>(material)
        else {
            return failed(FailureCode::Configuration, false);
        };
        // A GitLab runner takes one job; the URL is checked here as the
        // manager checks it, so a bad one never reaches the verify call.
        if prepared.mode != RunnerMode::Ephemeral || !valid_gitlab_url(&url) {
            return failed(FailureCode::Configuration, false);
        }
        // The Docker executor needs the host's daemon (Prepare refuses a
        // GitLab profile without the socket).
        if !request.docker_socket {
            return failed(FailureCode::Configuration, false);
        }
        let Some(socket) = &self.socket else {
            return failed(FailureCode::Permission, false);
        };
        let name = format!("gridops-{environment}");
        // A retried start finds the container it already created.
        if let Ok(id) = docker(&["inspect", "-f", "{{.Id}}", &name]).await {
            return started(start, id);
        }
        let mut args = self.create_args(&name, environment, prepared);
        // The Docker executor keeps each job's files in its own containers and
        // volumes on the host's daemon, so unlike GitHub's runner this one
        // needs no shared work folder.
        args.extend(["-v".into(), format!("{socket}:/var/run/docker.sock")]);
        for variable in gitlab_runner_env(&url, wait_timeout_seconds) {
            args.extend(["-e".into(), variable]);
        }
        args.extend([
            String::from(prepared.image.clone()),
            "/bin/bash".into(),
            "-c".into(),
            gitlab_runner_script(),
        ]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let Ok(id) = docker(&args).await else {
            return failed(FailureCode::Runtime, true);
        };
        let ending = start_gitlab_runner(&id, &token).await;
        if ending == GitlabStart::Ready {
            return started(start, id);
        }
        // Only a successful Start binds the container to its environment, so
        // nothing later could remove it: remove it now.
        let _ = docker(&["rm", "-f", &id]).await;
        match ending {
            GitlabStart::Exited(GITLAB_EXIT_REGISTRATION_REFUSED) => failed_because(
                FailureCode::Configuration,
                false,
                diagnostic(DiagnosticCode::RegistrationRefused),
            ),
            _ => failed(FailureCode::Runtime, true),
        }
    }

    async fn owned(&self, resource: &LocalResourceIdentity) -> Option<String> {
        let LocalResourceIdentity::Docker { object_id } = resource else {
            return None;
        };
        let id = object_id.as_str();
        let label = docker(&[
            "inspect",
            "-f",
            &format!("{{{{index .Config.Labels \"{LABEL}\"}}}}"),
            id,
        ])
        .await
        .ok()?;
        (!label.is_empty()).then(|| id.to_owned())
    }
}

impl DockerRuntime {
    /// Why Docker can't be offered on this host, if it can't.
    pub async fn problem(&self) -> Option<String> {
        docker_backend(self)
            .await
            .err()
            .map(|error| format!("{error:#}"))
    }
}

/// The host package cache (#298).
impl DockerRuntime {
    /// GitHub runner containers get `cache` (see [`PackageCache::runner_args`]); GitLab runners
    /// never do.
    #[must_use]
    pub fn with_package_cache(mut self, cache: PackageCache) -> Self {
        self.package_cache = Some(cache);
        self
    }

    /// A GitHub Start's part of the package cache, when the agent has one: prepares its folders
    /// (on every Start, since the hourly check or an operator may have taken them away), adds
    /// its arguments to `args`, and remembers `image` for emptying it. Answers the lock to hold
    /// until the runner runs. A missing or unwritable state directory refuses the Start
    /// (`Configuration, false`), so no runner starts without its cache; another IO error is
    /// `Runtime, true`.
    async fn add_package_cache(
        &self,
        args: &mut Vec<String>,
        image: &str,
    ) -> Result<Option<tokio::sync::RwLockReadGuard<'_, ()>>, Refusal> {
        let Some(cache) = &self.package_cache else {
            return Ok(None);
        };
        let held = cache.starting().await;
        cache.prepare().map_err(|error| {
            let reason = format!(
                "Could not prepare the package cache {}, so the runner is not started without it: {error}",
                cache.root().display()
            );
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) {
                Refusal::configuration(reason)
            } else {
                Refusal::runtime(reason)
            }
        })?;
        args.extend(cache.runner_args());
        cache.remember_image(image);
        Ok(Some(held))
    }
}

/// The hourly check of the host package cache (#298): when it holds more than its limit and none
/// of the agent's runner containers is running, it is moved aside (under the lock Start holds,
/// so no runner starts in between), fresh empty folders take its place, and the old tree is
/// deleted by a throwaway container from the image of the last runner that got the cache
/// (`remove_shared_folder`): the files a root job wrote are not the agent's to delete. Answers
/// whether it emptied the cache.
///
/// Every container with the agent's label counts as running a job, GitLab runners included,
/// although they never get the cache: that is the plain reading of "no runner container of the
/// agent", and it never empties the cache under a job. A machine that always runs a runner (a
/// persistent one) therefore never has its cache emptied.
///
/// Before any runner got the cache since the agent started, there is no image to empty it with,
/// so it is left alone. A tree a failed emptying left behind is emptied again on the next check.
pub async fn check_package_cache(cache: &PackageCache) -> anyhow::Result<bool> {
    let Some(image) = cache.image() else {
        tracing::debug!(
            "Package cache: no runner has used it since the agent started, so it is not checked"
        );
        return Ok(false);
    };
    remove_package_cache_leftovers(cache, &image).await;
    let used = cache.used_bytes().await?;
    if used <= cache.max_bytes() {
        tracing::debug!(
            "Package cache {}: {used} bytes, within its limit of {} bytes",
            cache.root().display(),
            cache.max_bytes()
        );
        return Ok(false);
    }
    let aside = {
        let _held = cache.checking().await;
        let listing = docker(&[
            "ps",
            "-q",
            "--no-trunc",
            "--filter",
            &format!("label={LABEL}"),
        ])
        .await?;
        if !package_cache::should_empty(used, cache.max_bytes(), &listing) {
            tracing::debug!(
                "Package cache {}: {used} bytes, over its limit of {} bytes, but a runner is running, so it is kept for now",
                cache.root().display(),
                cache.max_bytes()
            );
            return Ok(false);
        }
        cache.move_aside()?
    };
    tracing::info!(
        "Emptying the package cache {}: {used} bytes, over its limit of {} bytes, and no runner is running",
        cache.root().display(),
        cache.max_bytes()
    );
    remove_shared_folder(&aside.display().to_string(), &image).await;
    Ok(true)
}

/// Deletes the caches an earlier check moved aside and could not delete.
async fn remove_package_cache_leftovers(cache: &PackageCache, image: &str) {
    for leftover in cache.leftovers() {
        tracing::info!(
            "Removing {}, which an earlier emptying of the package cache left",
            leftover.display()
        );
        remove_shared_folder(&leftover.display().to_string(), image).await;
    }
}

/// The hourly integrity pass of the host package cache (#300), run after the size check when that
/// check did not empty the cache. It works only while none of the agent's runner containers is
/// running, from the image of the last runner that got the cache (with none since the agent
/// started, it is skipped), and it never keeps a GitHub Start waiting for more than a few seconds:
///
/// - **Cargo.** Outside the lock, every `.crate` is hashed against its index cache
///   ([`cargo::evictions`]), on a blocking thread. Under the lock, after listing the runners, only
///   the candidates are hashed again (Cargo may have replaced one since), and those still failing
///   are deleted in one throwaway container ([`delete_cargo_evictions`]). That takes seconds.
/// - **Composer.** The same way, outside the lock every archive and metadata file is checked
///   ([`composer::evictions`]), and under it the candidates are checked again and deleted in one
///   throwaway container ([`delete_composer_evictions`], #391).
/// - **npm.** Still under the lock, `npm cache verify` runs in its own named container until it
///   ends, or until a Start signals ([`PackageCache::starting`]): then the container is removed
///   with `docker rm -f` and the lock let go. cacache writes each entry atomically, so a verify cut
///   short leaves the cache valid.
///
/// The Start signal is listened for from before the lock is asked for, so a Start that waits for
/// the lock at any point of the pass is seen, and one before the pass is not. Answers an error only
/// when the walk or the listing fails; a failed deletion or verify is logged, never an error.
pub async fn verify_package_cache(cache: &PackageCache) -> anyhow::Result<()> {
    let Some(image) = cache.image() else {
        tracing::debug!(
            "Package cache: no runner has used it since the agent started, so its integrity pass is skipped"
        );
        return Ok(());
    };
    let root = cache.root();
    let home = root.join("cargo");
    let composer_root = root.join(package_cache::COMPOSER);
    let (candidates, composer_candidates) = {
        let home = home.clone();
        let composer_root = composer_root.clone();
        tokio::task::spawn_blocking(move || {
            (cargo::evictions(&home), composer::evictions(&composer_root))
        })
        .await?
    };
    let start = cache.next_start();
    tokio::pin!(start);
    start.as_mut().enable();
    let _held = cache.checking().await;
    let listing = docker(&[
        "ps",
        "-q",
        "--no-trunc",
        "--filter",
        &format!("label={LABEL}"),
    ])
    .await?;
    if !package_cache::no_runner_running(&listing) {
        tracing::debug!(
            "Package cache {}: a runner is running, so the integrity pass is skipped",
            root.display()
        );
        return Ok(());
    }
    if start_waiting(start.as_mut()) {
        tracing::info!(
            "Package cache {}: a GitHub Start is waiting, so the integrity pass is put off to the next hour",
            root.display()
        );
        return Ok(());
    }
    let evicted = delete_cargo_evictions(&home, &image, candidates).await
        + delete_composer_evictions(&composer_root, &image, composer_candidates).await;
    if start_waiting(start.as_mut()) {
        tracing::info!(
            "Package cache {}: a GitHub Start is waiting, so npm cache verify is put off to the next hour",
            root.display()
        );
        return Ok(());
    }
    let verified = verify_npm_cache(cache, &image, start).await;
    if evicted == 0 && verified {
        tracing::debug!(
            "Package cache {}: the integrity pass found nothing to evict",
            root.display()
        );
    }
    Ok(())
}

/// Whether the Start signal `start` has fired, without waiting for it.
fn start_waiting(start: Pin<&mut tokio::sync::futures::Notified<'_>>) -> bool {
    start
        .poll(&mut Context::from_waker(Waker::noop()))
        .is_ready()
}

/// The Cargo half of the integrity pass, under the lock with no runner running: the `candidates`
/// hashed again, and those still failing deleted in **one** throwaway container from `image`,
/// with the Cargo home bind-mounted and the paths as separate arguments after `--` (never through
/// a shell). Answers how many entries it deleted; a failure is logged.
async fn delete_cargo_evictions(home: &Path, image: &str, candidates: Vec<Eviction>) -> usize {
    if candidates.is_empty() {
        return 0;
    }
    let confirmed = {
        let walked = home.to_path_buf();
        match tokio::task::spawn_blocking(move || cargo::recheck(&walked, &candidates)).await {
            Ok(confirmed) => confirmed,
            Err(error) => {
                tracing::warn!(
                    "Package cache {}: could not hash the crates again before deleting them: {error}",
                    home.display()
                );
                return 0;
            }
        }
    };
    if confirmed.is_empty() {
        return 0;
    }
    let (paths, covered) = cargo::deletion_paths(home, &confirmed);
    let mount = format!(
        "type=bind,source={},target={CARGO_DELETION_MOUNT_POINT}",
        home.display()
    );
    let mut args = throwaway_run("rm");
    args.extend([
        "--mount",
        &mount,
        "--workdir",
        CARGO_DELETION_MOUNT_POINT,
        image,
        "-rf",
        "--",
    ]);
    args.extend(paths.iter().map(String::as_str));
    if let Err(error) = docker(&args).await {
        tracing::warn!(
            "Package cache {}: could not delete the crates that failed their check: {error:#}",
            home.display()
        );
        return 0;
    }
    let deleted = confirmed.get(..covered).unwrap_or_default();
    for eviction in deleted {
        tracing::info!(
            "Package cache {}: evicted {} ({}, {} bytes)",
            home.display(),
            eviction.path.display(),
            eviction.reason,
            eviction.bytes
        );
    }
    let bytes: u64 = deleted.iter().map(|eviction| eviction.bytes).sum();
    tracing::info!(
        "Package cache {}: the integrity pass evicted {} entries, {bytes} bytes",
        home.display(),
        deleted.len()
    );
    if covered < confirmed.len() {
        tracing::info!(
            "Package cache {}: {} more entries to evict wait for the next pass",
            home.display(),
            confirmed.len() - covered
        );
    }
    deleted.len()
}

/// The Composer half of the integrity pass (#391), under the lock with no runner running, as the
/// Cargo half: the `candidates` checked again, and those still failing deleted in **one**
/// throwaway container from `image`, with the Composer cache folder bind-mounted and the paths as
/// separate arguments after `--`. Answers how many entries it deleted; a failure is logged.
async fn delete_composer_evictions(
    root: &Path,
    image: &str,
    candidates: Vec<composer::Eviction>,
) -> usize {
    if candidates.is_empty() {
        return 0;
    }
    let confirmed = {
        let walked = root.to_path_buf();
        match tokio::task::spawn_blocking(move || composer::recheck(&walked, &candidates)).await {
            Ok(confirmed) => confirmed,
            Err(error) => {
                tracing::warn!(
                    "Package cache {}: could not check the Composer entries again before deleting them: {error}",
                    root.display()
                );
                return 0;
            }
        }
    };
    if confirmed.is_empty() {
        return 0;
    }
    let (paths, covered) = composer::deletion_paths(&confirmed);
    let mount = format!(
        "type=bind,source={},target={COMPOSER_DELETION_MOUNT_POINT}",
        root.display()
    );
    let mut args = throwaway_run("rm");
    args.extend([
        "--mount",
        &mount,
        "--workdir",
        COMPOSER_DELETION_MOUNT_POINT,
        image,
        "-rf",
        "--",
    ]);
    args.extend(paths.iter().map(String::as_str));
    if let Err(error) = docker(&args).await {
        tracing::warn!(
            "Package cache {}: could not delete the Composer entries that failed their check: {error:#}",
            root.display()
        );
        return 0;
    }
    let deleted = confirmed.get(..covered).unwrap_or_default();
    for eviction in deleted {
        tracing::info!(
            "Package cache {}: evicted {} ({}, {} bytes)",
            root.display(),
            eviction.path.display(),
            eviction.reason,
            eviction.bytes
        );
    }
    if covered < confirmed.len() {
        tracing::info!(
            "Package cache {}: {} more Composer entries to evict wait for the next pass",
            root.display(),
            confirmed.len() - covered
        );
    }
    deleted.len()
}

/// The npm half of the integrity pass, under the lock with no runner running: `npm cache verify`
/// in a container named after the cache, from `image`, until it ends or `start` fires. Any way
/// it ends other than by itself removes the container with `docker rm -f`, since stopping the
/// `docker run` client leaves the container running. Answers whether the verify ran to its end
/// and succeeded; a failure is logged at warn, a verify cut short at info.
async fn verify_npm_cache(
    cache: &PackageCache,
    image: &str,
    start: Pin<&mut tokio::sync::futures::Notified<'_>>,
) -> bool {
    let root = cache.root();
    let name = npm_verify_container(&root);
    // One a stopped agent left running.
    if let Err(error) = remove_container(&name).await {
        tracing::warn!(
            "Package cache {}: could not remove a leftover npm cache verify container {name}, so npm cache verify is skipped: {error:#}",
            root.display()
        );
        return false;
    }
    let verify = cache.npm_verify_args(image);
    let mut args = throwaway_run("npm");
    args.extend(["--name", &name]);
    args.extend(verify.iter().map(String::as_str));
    tokio::select! {
        biased;
        () = start => {
            if let Err(error) = remove_container(&name).await {
                tracing::warn!(
                    "Package cache {}: could not remove the npm cache verify container {name}: {error:#}",
                    root.display()
                );
            }
            tracing::info!(
                "Package cache {}: npm cache verify was cut short for a GitHub Start; the cache stays valid",
                root.display()
            );
            false
        }
        result = docker(&args) => match result {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(
                    "Package cache {}: npm cache verify failed: {error:#}",
                    root.display()
                );
                // Still running when `docker` gave up waiting for it.
                let _ = remove_container(&name).await;
                false
            }
        },
    }
}

/// The name of the `npm cache verify` container of the cache at `root`: the same on every pass,
/// so a leftover one is found, and different for two agents sharing one Docker daemon.
fn npm_verify_container(root: &Path) -> String {
    cache_container("gridops-npm-verify-", root)
}

/// The fixed name of a cache's long-running container: `prefix`, then the first 6 bytes of the
/// SHA-256 of the cache's `root`, in hexadecimal.
fn cache_container(prefix: &str, root: &Path) -> String {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
    let mut name = String::from(prefix);
    for byte in digest.iter().take(6) {
        use std::fmt::Write as _;
        let _ = write!(name, "{byte:02x}");
    }
    name
}

/// `docker rm -f name`; a container that is already gone, or already being removed, is no error.
async fn remove_container(name: &str) -> anyhow::Result<()> {
    match docker(&["rm", "-f", name]).await {
        Err(error)
            if !missing(&error)
                && !error
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("already in progress") =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

/// The verified runner cache (#299).
impl DockerRuntime {
    /// GitHub runner containers get `cache` (see [`RunnerCache::runner_args`]): Start mounts the
    /// action archives and each verified tool-store unit read-only into the runner's tool cache,
    /// nothing being copied (#365), and Cleanup reads the worker log and harvests the tools the
    /// job added. GitLab runners never get it. A cache error never fails a runner: it is logged,
    /// and the runner goes on without that part of the cache.
    #[must_use]
    pub fn with_runner_cache(mut self, cache: RunnerCache) -> Self {
        self.runner_cache = Some(cache);
        self
    }

    /// A GitHub Start's part of the runner cache, when the agent has one: deletes the archives
    /// that no longer match their SHA-256 (which takes the cache's exclusive lock, so first), then, under
    /// its shared lock (answered, to hold until `docker start` has set up the mounts), creates the
    /// runner's folders and the units' mount points and adds their arguments to `args`. A runner
    /// sharing the socket gets the units in `<work folder>/_tool`. With that folder in memory the
    /// mount points are made in it, the one thing here that can fail.
    async fn add_runner_cache(
        &self,
        args: &mut Vec<String>,
        environment: PreparedEnvironmentId,
        shared: bool,
        in_memory: Option<&Folder>,
        image: &str,
    ) -> Result<Option<tokio::sync::RwLockReadGuard<'_, ()>>, NotLaunched> {
        let Some(cache) = self.runner_cache.as_ref() else {
            return Ok(None);
        };
        cache.verify_archives().await;
        let held = cache.reading().await;
        let work = self.roots.of(environment).work;
        args.extend(match in_memory {
            Some(folder) => {
                folder
                    .make_folders(&cache.mount_points(environment, &work))
                    .await?;
                cache.start_args_with_mount_points_made(environment, &work)
            }
            None => cache.start_args(environment, shared.then_some(work.as_path())),
        });
        cache.remember_image(image);
        Ok(Some(held))
    }

    /// After a failed Start: no container holds the runner's tool folder, so no Cleanup could ever
    /// find it. It holds only the agent's mount points unless a job ran, so it is removed directly,
    /// and through a throwaway container of the runner's image otherwise.
    async fn remove_runner_tools_after_failed_start(&self, request: &HelperRequest) {
        let (Some(cache), Some(environment)) = (&self.runner_cache, request.environment_id) else {
            return;
        };
        let folders = cache.runner_tools_present(environment);
        if folders.is_empty() {
            return;
        }
        let image = request
            .prepared
            .as_ref()
            .map(|prepared| String::from(prepared.image.clone()))
            .or_else(|| cache.image());
        for folder in folders {
            remove_runner_folder(&folder, image.as_deref(), "Runner cache").await;
        }
    }

    /// Cleanup's part before `docker rm`: where the runner's tool cache and worker log are, and,
    /// when the log is in the container, a copy of its `_diag` (`docker cp`, which a removed
    /// container no longer answers).
    async fn runner_cache_before_rm(
        &self,
        id: &str,
        mounts: Option<&str>,
    ) -> Option<RunnerCleanup> {
        let cache = self.runner_cache.clone()?;
        let mounts: Vec<&str> = mounts?
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let sources = runner_cache::cleanup_sources(
            &mounts,
            &self.roots.work,
            &self.roots.runners,
            cache.root(),
        );
        let (diag, copy) = match &sources.worker_log {
            runner_cache::WorkerLog::Host(diag) => (Some(diag.clone()), None),
            runner_cache::WorkerLog::Container => match copy_worker_logs(&cache, id).await {
                Some(copy) => (Some(copy.join("_diag")), Some(copy)),
                None => (None, None),
            },
        };
        Some(RunnerCleanup {
            cache,
            tool_cache: sources.tool_cache,
            work: sources.work,
            diag,
            copies: copy.into_iter().collect(),
        })
    }
}

/// What Cleanup still does for the runner cache once the container is gone.
struct RunnerCleanup {
    cache: RunnerCache,
    tool_cache: Option<PathBuf>,
    /// The work folder of a runner sharing the socket, whose checkouts name Go versions (#378).
    work: Option<PathBuf>,
    diag: Option<PathBuf>,
    /// The staging folders holding copies: of a container's `_diag`, and of what is read of a work
    /// folder in memory (#414).
    copies: Vec<PathBuf>,
}

impl RunnerCleanup {
    /// Reads the tool cache and the checkouts from `copied`, the copy of a work folder in memory.
    fn read_from(&mut self, copied: CopiedWork) {
        self.tool_cache = copied.tool_cache;
        self.work = copied.work;
        self.copies.push(copied.folder);
    }

    /// Records the archives the worker log names and the Go versions the work folder's checkouts
    /// ask for, and harvests the tool cache. Failures are logged: they never fail the Cleanup.
    async fn finish(self) {
        if let Some(work) = &self.work {
            if let Err(error) = self.cache.record_go_requests(work).await {
                tracing::warn!(
                    "Runner cache: could not record the Go versions the job in {} asked for: {error:#}",
                    work.display()
                );
            }
        }
        if let Some(diag) = &self.diag {
            if let Err(error) = self.cache.record_worker_logs(diag).await {
                tracing::warn!(
                    "Runner cache: could not read the worker log in {}: {error:#}",
                    diag.display()
                );
            }
        }
        if let Some(tool_cache) = &self.tool_cache {
            if let Err(error) = self.cache.harvest(tool_cache).await {
                tracing::warn!(
                    "Runner cache: could not harvest the tool cache {}: {error:#}",
                    tool_cache.display()
                );
            }
        }
        self.discard().await;
    }

    /// Removes the copies.
    async fn discard(self) {
        for copy in &self.copies {
            let _ = remove_tree(copy).await;
        }
    }
}

/// Copies a stopped runner container's `<working directory>/_diag` (where pl-runner's runner
/// writes it) into a staging folder of the cache, answering that folder.
async fn copy_worker_logs(cache: &RunnerCache, id: &str) -> Option<PathBuf> {
    let working_dir = docker(&["inspect", "-f", "{{.Config.WorkingDir}}", id])
        .await
        .ok()
        .filter(|dir| dir.starts_with('/'))?;
    let copy = match cache.new_staging("diag") {
        Ok(copy) => copy,
        Err(error) => {
            tracing::warn!("Runner cache: could not stage the worker log of {id}: {error}");
            return None;
        }
    };
    let source = format!("{id}:{}/_diag", working_dir.trim_end_matches('/'));
    let target = copy.join("_diag").display().to_string();
    match docker(&["cp", &source, &target]).await {
        Ok(_) => Some(copy),
        Err(error) => {
            tracing::debug!("Runner cache: no worker log in {source}: {error:#}");
            let _ = remove_tree(&copy).await;
            None
        }
    }
}

/// Removes a runner's own folder of the cache named `cache` (for its log line): directly when it
/// holds only what the agent can delete, else with [`remove_shared_folder`] from `image` (a root
/// job's files are not the agent's to delete).
async fn remove_runner_folder(folder: &Path, image: Option<&str>, cache: &str) {
    if remove_tree(folder).await.is_ok() {
        return;
    }
    if let Some(image) = image {
        remove_shared_folder(&folder.display().to_string(), image).await;
    } else {
        tracing::warn!(
            "{cache}: could not remove {}; no runner has used the cache since the agent started, so there is no image to remove it with yet",
            folder.display()
        );
    }
}

/// The hourly pass of the runner cache (#299):
/// - converts tool-store entries of the layout before #365 into units, by renames;
/// - re-hashes every action archive and tool-store unit and evicts what does not match, what has
///   no record, archives not used for 14 days and tools harvested over 30 days ago;
/// - removes runners' tool folders older than an hour that no container of the agent holds (in
///   any state: a stopped one still waits for its Cleanup), listed and moved aside under the
///   cache's exclusive lock so no Start can mount one in between, then deleted outside it;
/// - evicts over `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB`;
/// - deletes the evicted units no container of the agent (in any state) mounts any more (#365):
///   eviction moves a unit aside into `evicted/`, as a runner may have it mounted read-only.
///
/// It logs every eviction and one summary line. A Docker listing that fails skips only the
/// runner folders, or only the deletion of evicted units, and is answered as the error.
pub async fn check_runner_cache(cache: &RunnerCache) -> anyhow::Result<()> {
    let mut summary = PassSummary::default();
    cache.convert_old_entries(&mut summary).await;
    cache.verify_and_expire(&mut summary).await;
    let removed = remove_stale_runner_tools(cache).await;
    if let Ok(count) = &removed {
        summary.runner_folders_removed = *count;
    }
    cache.enforce_cap(&mut summary).await;
    // Overlay volumes left by a container removed without `-v` hold their units as lower folders
    // until they go: only volumes no container uses are pruned (#377).
    if let Err(error) = docker(&[
        "volume",
        "prune",
        "-f",
        "--filter",
        &format!("label={}", runner_cache::OVERLAY_LABEL),
    ])
    .await
    {
        tracing::warn!("Runner cache: could not prune unused overlay volumes: {error:#}");
    }
    let evictions = cache.evictions();
    let deleted = match mounted_evictions(&evictions).await {
        Ok(mounted) => {
            cache.remove_unmounted_evictions(evictions, &mounted).await;
            Ok(())
        }
        Err(error) => Err(error),
    };
    tracing::info!(
        "Runner cache {}: {} entries evicted ({} bytes freed), {} runner tool folders removed; {} of {} bytes used",
        cache.root().display(),
        summary.evicted,
        summary.freed_bytes,
        summary.runner_folders_removed,
        summary.used_bytes,
        cache.max_bytes()
    );
    removed.map(|_| ()).and(deleted)
}

/// See [`check_runner_cache`]: answers how many folders were moved aside this pass.
async fn remove_stale_runner_tools(cache: &RunnerCache) -> anyhow::Result<usize> {
    let moved = {
        let _held = cache.writing().await;
        let owned = owned_environments().await?;
        cache.move_stale_runner_tools_aside(&owned)?
    };
    let image = cache.image();
    for leftover in cache.removal_leftovers() {
        remove_runner_folder(&leftover, image.as_deref(), "Runner cache").await;
    }
    Ok(moved)
}

/// The environments that have a container of the agent, in any state (`docker ps -a`): a stopped
/// one still waits for its Cleanup, which needs the runner's folders. The hourly passes of the
/// runner cache and the Playwright cache call it, each under its own lock.
async fn owned_environments() -> anyhow::Result<std::collections::HashSet<String>> {
    let listing = docker(&[
        "ps",
        "-a",
        "--no-trunc",
        "--filter",
        &format!("label={LABEL}"),
        "--format",
        &format!("{{{{.Label \"{LABEL}\"}}}}"),
    ])
    .await?;
    Ok(listing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// The Playwright browser cache (#304).
impl DockerRuntime {
    /// GitHub runner containers get `cache` (see [`PlaywrightCache::runner_args`]): Start mounts
    /// each runner's own folder read-write and each verified store entry read-only, nothing being
    /// copied (#357), and Cleanup harvests the complete installs in the runner's own folder;
    /// Prepare and Start remember the runner's image in it. GitLab runners never get it. A cache
    /// error never fails a runner: it is logged, and the runner goes on without cached browsers.
    #[must_use]
    pub fn with_playwright_cache(mut self, cache: PlaywrightCache) -> Self {
        self.playwright_cache = Some(cache);
        self
    }

    /// A GitHub Start's part of the Playwright cache, when the agent has one: under the cache's
    /// shared lock (answered, to hold until `docker start` has set up the mounts), creates the
    /// runner's own folder and adds its arguments to `args`.
    async fn add_playwright_cache(
        &self,
        args: &mut Vec<String>,
        environment: PreparedEnvironmentId,
        image: &str,
    ) -> Option<tokio::sync::RwLockReadGuard<'_, ()>> {
        let cache = self.playwright_cache.as_ref()?;
        let held = cache.reading().await;
        args.extend(cache.start_args(environment));
        cache.remember_image(image);
        Some(held)
    }

    /// After a failed Start: no container holds the runner's Playwright folder, so no Cleanup could
    /// ever find it. It is removed directly, or through a throwaway container of the runner's image
    /// (else of the last image the cache remembered) when a job wrote into it as root.
    async fn remove_playwright_folder_after_failed_start(&self, request: &HelperRequest) {
        let (Some(cache), Some(environment)) = (&self.playwright_cache, request.environment_id)
        else {
            return;
        };
        let Some(folder) = cache.runner_folder_present(environment) else {
            return;
        };
        let image = request
            .prepared
            .as_ref()
            .map(|prepared| String::from(prepared.image.clone()))
            .or_else(|| cache.image());
        remove_runner_folder(&folder, image.as_deref(), "Playwright cache").await;
    }

    /// Cleanup's part before `docker rm`: the runner's own Playwright folder, from the container's
    /// mounts (`container_mounts`: the image, then one source per line).
    fn playwright_folder_before_rm(&self, mounts: Option<&str>) -> Option<PathBuf> {
        let cache = self.playwright_cache.as_ref()?;
        let sources: Vec<&str> = mounts?.lines().skip(1).collect();
        cache.mounted_folder(&sources)
    }

    /// Cleanup's part after `docker rm`, before the runner's folder is removed: harvests it into
    /// the store. Failures are logged: they never fail the Cleanup.
    async fn harvest_playwright_folder(&self, folder: &Path) {
        let Some(cache) = &self.playwright_cache else {
            return;
        };
        if let Err(error) = cache.harvest(folder).await {
            tracing::warn!(
                "Playwright cache: could not harvest the runner folder {}: {error:#}",
                folder.display()
            );
        }
    }
}

/// The hourly pass of the Playwright cache (#304):
/// - re-hashes every stored browser and evicts what does not match, what has no manifest and what
///   was harvested over 30 days ago;
/// - removes runners' Playwright folders older than an hour that no container of the agent holds
///   (in any state), listed and moved aside under the cache's exclusive lock so no Start can mount
///   one in between, then deleted outside it;
/// - evicts over `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB`, oldest harvest first;
/// - deletes the evicted browsers no container of the agent (in any state) mounts any more (#357):
///   eviction moves an entry aside into `evicted/`, as a runner may have it mounted read-only.
///
/// It logs every eviction and one summary line. A Docker listing that fails skips only the runner
/// folders, or only the deletion of evicted browsers, and is answered as the error.
pub async fn check_playwright_cache(cache: &PlaywrightCache) -> anyhow::Result<()> {
    let mut summary = PassSummary::default();
    cache.verify_and_expire(&mut summary).await;
    let removed = remove_stale_playwright_folders(cache).await;
    if let Ok(count) = &removed {
        summary.runner_folders_removed = *count;
    }
    cache.enforce_cap(&mut summary).await;
    let evictions = cache.evictions();
    let deleted = match mounted_evictions(&evictions).await {
        Ok(mounted) => {
            cache.remove_unmounted_evictions(evictions, &mounted).await;
            Ok(())
        }
        Err(error) => Err(error),
    };
    tracing::info!(
        "Playwright cache {}: {} entries evicted ({} bytes freed), {} runner folders removed; {} of {} bytes used",
        cache.root().display(),
        summary.evicted,
        summary.freed_bytes,
        summary.runner_folders_removed,
        summary.used_bytes,
        cache.max_bytes()
    );
    removed.map(|_| ()).and(deleted)
}

/// For the hourly passes of both caches that evict while a runner may mount ([`check_runner_cache`],
/// [`check_playwright_cache`]): of the store paths `evictions` were moved from, those a container
/// of the agent mounts; the cache then deletes the others. Lists Docker only when one waits.
async fn mounted_evictions(
    evictions: &[verified_tree::Eviction],
) -> anyhow::Result<std::collections::HashSet<PathBuf>> {
    if evictions.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let sources: Vec<&Path> = evictions
        .iter()
        .map(verified_tree::Eviction::source)
        .collect();
    mounted_by_owned_containers(&sources).await
}

/// Of `sources`, those that a container of the agent, in any state, bind-mounts, or that an overlay
/// volume of the agent has as its lower folder: `docker ps -a` prints each container's mount
/// sources as configured (a renamed source still by its old path), joined by `,` (`--no-trunc`
/// keeps them whole). A source is matched whole between separators, so one with a `,` in it is
/// never missed; a mismatch can only keep a folder longer. A volume's sources are its `lowerdir`
/// ([`overlay_lower_folders`]), whether or not a container still uses it (#377).
async fn mounted_by_owned_containers(
    sources: &[&Path],
) -> anyhow::Result<std::collections::HashSet<PathBuf>> {
    let listing = docker(&[
        "ps",
        "-a",
        "--no-trunc",
        "--filter",
        &format!("label={LABEL}"),
        "--format",
        "{{.Mounts}}",
    ])
    .await?;
    let lines: Vec<String> = listing
        .lines()
        .map(|line| format!(",{},", line.trim()))
        .collect();
    let lowers = overlay_lower_folders().await?;
    Ok(sources
        .iter()
        .filter(|source| {
            let wanted = format!(",{},", source.display());
            lines.iter().any(|line| line.contains(&wanted)) || lowers.contains(**source)
        })
        .map(|source| source.to_path_buf())
        .collect())
}

/// The lower folder of every overlay volume of the agent (#377): `docker volume ls` by the label,
/// then each one's `o` option. A volume removed between the two fails the inspect, and so the
/// pass, which then deletes nothing: a mismatch can only keep a folder longer.
async fn overlay_lower_folders() -> anyhow::Result<std::collections::HashSet<PathBuf>> {
    let names = docker(&[
        "volume",
        "ls",
        "-q",
        "--filter",
        &format!("label={}", runner_cache::OVERLAY_LABEL),
    ])
    .await?;
    let names: Vec<&str> = names.split_whitespace().collect();
    if names.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let mut args = vec!["volume", "inspect", "--format", "{{index .Options \"o\"}}"];
    args.extend(names);
    let options = docker(&args).await?;
    Ok(runner_cache::overlay_lower_folders(&options)
        .into_iter()
        .collect())
}

/// See [`check_playwright_cache`]: answers how many folders were moved aside this pass.
async fn remove_stale_playwright_folders(cache: &PlaywrightCache) -> anyhow::Result<usize> {
    let moved = {
        let _held = cache.writing().await;
        let owned = owned_environments().await?;
        cache.move_stale_runner_folders_aside(&owned)?
    };
    let image = cache.image();
    for leftover in cache.removal_leftovers() {
        remove_runner_folder(&leftover, image.as_deref(), "Playwright cache").await;
    }
    Ok(moved)
}

/// How long a prefetch's dry run may take: `npx` downloads the `playwright` package, then
/// Playwright only resolves the folders.
const PREFETCH_DRY_RUN_LIMIT: Duration = Duration::from_mins(5);
/// How long a prefetch's install may take: every browser of the kinds the store holds, over a slow
/// uplink (the lossy host's ~2 MB/s takes about 4 minutes per browser set).
const PREFETCH_INSTALL_LIMIT: Duration = Duration::from_hours(1);
/// The prefetch container's memory limit.
const PREFETCH_MEMORY: &str = "2g";
/// The prefetch container's user when the agent itself runs as root: `nobody`.
const PREFETCH_FALLBACK_USER: &str = "65534:65534";

/// One round of the Playwright cache's prefetch (#335), which `main.rs` runs every
/// [`playwright::SIGHTING_INTERVAL`] with `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on`. When
/// [`Prefetch`] decides a check is due (at agent start once a runner image is known, daily, or on
/// a runner downloading a revision the store lacks; never while one runs, never in the back-off,
/// never while no runner image is known), it runs the check to its end:
/// - removes leftover `prefetch/` children of a check an agent stopped in;
/// - takes the image the last GitHub Prepare or Start with the cache named, and the kinds the
///   store holds (none: nothing runs);
/// - reads the latest `playwright-core` version from the npm registry;
/// - in a fresh `prefetch/` child, runs Playwright's `install --dry-run` of that version in a
///   hardened container of that image, and when the store lacks a folder it names, the install;
/// - makes the install readable, harvests it into the store ([`PlaywrightCache::harvest`], the
///   only code that writes the store) and removes the folder, whatever the outcome.
///
/// A failure is logged at warn and backs off; it is never answered, and no runner waits for it.
pub async fn prefetch_playwright_browsers(prefetch: &Prefetch) {
    let Some(check) = prefetch.begin() else {
        return;
    };
    let outcome = prefetch_check(&check).await;
    if let Err(error) = &outcome {
        tracing::warn!(
            "Playwright cache: prefetch failed, so no check runs for an hour: {error:#}"
        );
    }
    check.finish(outcome.is_ok());
}

/// See [`prefetch_playwright_browsers`].
async fn prefetch_check(check: &playwright::Check) -> anyhow::Result<()> {
    let image = check.image();
    for leftover in check.leftovers() {
        remove_runner_folder(&leftover, image.as_deref(), "Playwright cache").await;
    }
    let image = image.context(
        "no GitHub runner has been prepared or started with the Playwright cache since the agent started, so there is no runner image to run the prefetch in",
    )?;
    let kinds = check.kinds();
    if kinds.is_empty() {
        tracing::info!(
            "Playwright cache: the store holds no Chromium, Firefox or WebKit build, so there is nothing to prefetch"
        );
        return Ok(());
    }
    let version = check.latest_version().await?;
    let folder = check.new_folder()?;
    let outcome = prefetch_into(check, &folder, &image, &version, &kinds).await;
    remove_runner_folder(&folder, Some(&image), "Playwright cache").await;
    outcome
}

/// The check's two runs into its own `folder`, then the harvest.
async fn prefetch_into(
    check: &playwright::Check,
    folder: &Path,
    image: &str,
    version: &playwright::Version,
    kinds: &[&str],
) -> anyhow::Result<()> {
    let cache = check.cache();
    let name = cache_container("gridops-playwright-prefetch-", cache.root());
    let user = prefetch_user(folder);
    let printed = prefetch_container(
        &name,
        &user,
        &playwright::prefetch_args(folder, image, version, kinds, true),
        PREFETCH_DRY_RUN_LIMIT,
    )
    .await
    .with_context(|| format!("Playwright {version}'s install --dry-run failed"))?;
    let pinned = playwright::pinned_folders(&printed)?;
    let lacking = check.lacking(&pinned);
    if lacking.is_empty() {
        tracing::info!(
            "Playwright cache: the store has every browser Playwright {version} pins ({}), so nothing is installed",
            pinned.join(", ")
        );
        return Ok(());
    }
    tracing::info!(
        "Playwright cache: prefetching Playwright {version}'s {} in {image}",
        lacking.join(", ")
    );
    prefetch_container(
        &name,
        &user,
        &playwright::prefetch_args(folder, image, version, kinds, false),
        PREFETCH_INSTALL_LIMIT,
    )
    .await
    .with_context(|| format!("Playwright {version}'s install failed"))?;
    make_readable(folder, image, "Playwright cache").await;
    cache
        .harvest(folder)
        .await
        .context("harvesting the prefetched browsers")?;
    let missing = check.lacking(&lacking);
    anyhow::ensure!(
        missing.is_empty(),
        "the prefetched {} did not reach the store",
        missing.join(", ")
    );
    tracing::info!(
        "Playwright cache: prefetched Playwright {version}'s {} into the store",
        lacking.join(", ")
    );
    Ok(())
}

/// One prefetch container, named `name`, with `args` from [`playwright::prefetch_args`], within
/// `limit`; answers what it printed. A leftover of that name is removed first. A sibling of
/// [`throwaway_run`] with the network on: removed when it ends, from an image already here, every
/// capability dropped and none added, no new privileges, a non-root `user`, a memory limit, no
/// runner label and only the mount in `args`. Any way it ends other than by its own success removes
/// it with `docker rm -f`, since stopping the `docker run` client leaves the container running.
async fn prefetch_container(
    name: &str,
    user: &str,
    args: &[String],
    limit: Duration,
) -> anyhow::Result<String> {
    remove_container(name)
        .await
        .with_context(|| format!("removing a leftover prefetch container {name}"))?;
    let mut run = vec![
        "run",
        "--rm",
        "--pull=never",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--user",
        user,
        "--memory",
        PREFETCH_MEMORY,
        "--entrypoint",
        "npx",
        "--name",
        name,
    ];
    run.extend(args.iter().map(String::as_str));
    let outcome = docker_within(limit, &run).await;
    if outcome.is_err() {
        // Still running when `docker` gave up waiting for it.
        let _ = remove_container(name).await;
    }
    outcome
}

/// The prefetch container's user: the owner of the check's `folder`, the agent itself, so the
/// install is the agent's to remove; `nobody` when the agent runs as root.
#[cfg(unix)]
fn prefetch_user(folder: &Path) -> String {
    use std::os::unix::fs::MetadataExt as _;
    match std::fs::metadata(folder) {
        Ok(metadata) if metadata.uid() != 0 => format!("{}:{}", metadata.uid(), metadata.gid()),
        _ => PREFETCH_FALLBACK_USER.to_owned(),
    }
}

#[cfg(not(unix))]
fn prefetch_user(_folder: &Path) -> String {
    PREFETCH_FALLBACK_USER.to_owned()
}

impl RuntimeHelper for DockerRuntime {
    async fn call(&self, request: HelperRequest) -> HelperResponse {
        match &request.operation {
            AgentOperation::PrepareEnvironment(prepare) => self.prepare(&request, prepare).await,
            AgentOperation::StartRunner(_) => self.start(&request).await,
            AgentOperation::Inspect { expected_resource } => {
                let LocalResourceIdentity::Docker { object_id } = expected_resource else {
                    return failed(FailureCode::Unsupported, false);
                };
                let state = docker(&[
                    "inspect",
                    "-f",
                    &format!("{{{{.State.Running}}}} {{{{index .Config.Labels \"{LABEL}\"}}}}"),
                    object_id.as_str(),
                ])
                .await;
                // A stopped or missing runner is reported as unavailable, which
                // tells the reconciler to retire it and clean it up. Docker
                // failing to answer says nothing about the runner, so it must
                // not read as an exit: that would kill a runner mid-job.
                match state {
                    // Running, and labelled as this agent's environment.
                    Ok(state)
                        if state.split_once(' ').is_some_and(|(running, label)| {
                            running == "true" && !label.is_empty()
                        }) =>
                    {
                        succeeded(SuccessEvidence::Inspected {
                            local_identity: Some(expected_resource.clone()),
                        })
                    }
                    // An exited GitLab runner says why it ended when the
                    // reason is its own: idle expiry or a refused token.
                    Ok(_) => failed_because(
                        FailureCode::ResourceUnavailable,
                        false,
                        match &request.prepared {
                            Some(prepared) if prepared.target.is_gitlab() => {
                                gitlab_exit_diagnostic(object_id.as_str()).await
                            }
                            _ => None,
                        },
                    ),
                    Err(error) if missing(&error) => {
                        failed(FailureCode::ResourceUnavailable, false)
                    }
                    Err(_) => failed(FailureCode::Runtime, true),
                }
            }
            AgentOperation::Stop {
                expected_resource,
                mode,
            } => {
                if let Some(id) = self.owned(expected_resource).await {
                    let result = match mode {
                        StopMode::IdleOnly => docker(&["stop", "-t", "60", &id]).await,
                        StopMode::CancelBusy => docker(&["kill", &id]).await,
                    };
                    if result.is_err() {
                        return failed(FailureCode::Runtime, true);
                    }
                }
                succeeded(SuccessEvidence::Stopped {
                    local_identity: expected_resource.clone(),
                })
            }
            AgentOperation::Cleanup { expected_resource } => {
                if let Some(id) = self.owned(expected_resource).await {
                    // Read the shared folders and image before the container goes.
                    let mounts = container_mounts(&id).await;
                    let roots: Vec<PathBuf> = self
                        .runner_cache
                        .as_ref()
                        .map(RunnerCache::runner_tools_root)
                        .into_iter()
                        .chain(
                            self.playwright_cache
                                .as_ref()
                                .map(PlaywrightCache::runners_root),
                        )
                        .chain([self.roots.work.clone(), self.roots.runners.clone()])
                        .collect();
                    let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
                    let leftover = mounts
                        .as_deref()
                        .and_then(|mounts| parse_shared_folders_leftover_in(mounts, &roots));
                    // The runner cache's worker log too, for a GitHub runner.
                    let github = !request
                        .prepared
                        .as_ref()
                        .is_some_and(|prepared| prepared.target.is_gitlab());
                    let (mut runner_cache, playwright_folder) = if github {
                        (
                            self.runner_cache_before_rm(&id, mounts.as_deref()).await,
                            self.playwright_folder_before_rm(mounts.as_deref()),
                        )
                    } else {
                        (None, None)
                    };
                    // `-v`: the anonymous overlay volumes of the tool store's units go with it (#377).
                    if docker(&["rm", "-f", "-v", &id]).await.is_err() {
                        if let Some(cleanup) = runner_cache {
                            cleanup.discard().await;
                        }
                        return failed(FailureCode::Runtime, true);
                    }
                    // After `docker rm`, so no process of the job can still write, and before the
                    // folders go.
                    let image = mounts
                        .as_deref()
                        .and_then(|mounts| mounts.lines().next())
                        .map(str::trim)
                        .filter(|image| !image.is_empty());
                    if let Some(image) = image {
                        if let Some(tool_cache) = runner_cache
                            .as_ref()
                            .and_then(|cleanup| cleanup.tool_cache.as_deref())
                        {
                            make_readable(tool_cache, image, "Runner cache").await;
                        }
                        if let Some(folder) = &playwright_folder {
                            make_readable(folder, image, "Playwright cache").await;
                        }
                    }
                    // The work folder in memory (#414), read as soon as nothing of the job runs, and
                    // given back before the harvest works on the copy.
                    if let Some(environment) = request.environment_id
                        && let Some(folder) =
                            self.work_folder_in_memory(Some(environment), mounts.as_deref())
                    {
                        folder
                            .log_use(&self.roots.of(environment).runner_root)
                            .await;
                        if let Some(cleanup) = &mut runner_cache
                            && let Some(copied) = folder.copy_out(&cleanup.cache).await
                        {
                            cleanup.read_from(copied);
                        }
                        folder.discard().await;
                    }
                    if let Some(cleanup) = runner_cache {
                        cleanup.finish().await;
                    }
                    // The runner's overlay folder: its writes into the tool store's units, which
                    // are never harvested (#377). A root job's files are not the agent's to delete.
                    if let (Some(cache), Some(environment)) =
                        (self.runner_cache.as_ref(), request.environment_id)
                    {
                        let overlays = cache.runner_overlays(environment);
                        if is_real_dir(&overlays) {
                            remove_runner_folder(&overlays, image, "Runner cache").await;
                        }
                    }
                    if let Some(folder) = &playwright_folder {
                        self.harvest_playwright_folder(folder).await;
                    }
                    if let Some((image, folders)) = leftover {
                        remove_shared_folders(&folders, &image).await;
                    }
                }
                let LocalResourceIdentity::Docker { object_id } = expected_resource else {
                    return failed(FailureCode::Unsupported, false);
                };
                match docker(&["inspect", object_id.as_str()]).await {
                    Err(error) if missing(&error) => {
                        // Of a container something else removed: it would hold its memory on.
                        if let Some(folder) =
                            self.work_folder_in_memory(request.environment_id, None)
                        {
                            folder.discard().await;
                        }
                        cleaned(Some(expected_resource))
                    }
                    _ => failed(FailureCode::Runtime, true),
                }
            }
            AgentOperation::InspectHost => succeeded(SuccessEvidence::Inspected {
                local_identity: None,
            }),
            _ => failed(FailureCode::Unsupported, false),
        }
    }

    async fn interrupted_start(&self, request: HelperRequest, _rebooted: bool) -> StartRemains {
        let Some(environment) = request.environment_id else {
            return StartRemains::Unknown;
        };
        let name = format!("gridops-{environment}");
        // A cleanup by placement asks the same question with less patience.
        let (attempts, limit) = if matches!(request.operation, AgentOperation::CleanupPlacement) {
            (DOCKER_CLEANUP_LOOKUP_ATTEMPTS, DOCKER_CLEANUP_LOOKUP_LIMIT)
        } else {
            (DOCKER_WAIT_ATTEMPTS, DOCKER_LIMIT)
        };
        // A container outlives a reboot, but Docker may still be starting
        // after one, and until it answers nothing can be said.
        for _ in 0..attempts {
            match docker_within(limit, &["inspect", "-f", "{{.Id}}", &name]).await {
                Ok(id) => {
                    return UpstreamText::new(id).map_or(StartRemains::Unknown, |object_id| {
                        StartRemains::Runner(LocalResourceIdentity::Docker { object_id })
                    });
                }
                Err(error) if missing(&error) => {
                    // What the sweep at the agent's start missed while Docker did not answer.
                    if let Some(folder) = self.work_folder_in_memory(Some(environment), None) {
                        folder.discard().await;
                    }
                    return StartRemains::Nothing;
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(3)).await,
            }
        }
        StartRemains::Unknown
    }

    /// `docker logs --follow` of a container this agent created, with
    /// Docker's timestamps, as the manager's live logs have them. Only stdout:
    /// it's where the job's console pages are mirrored, and one stream keeps
    /// the output identical every time it's read.
    async fn output(&self, resource: LocalResourceIdentity) -> Option<RunnerOutput> {
        let id = self.owned(&resource).await?;
        ChildOutput::spawn(Command::new("docker").args(["logs", "--follow", "--timestamps", &id]))
    }

    async fn backends(&self) -> Vec<ObservedBackend> {
        let result = docker_backend(self).await;
        let problem = result.as_ref().err().map(|error| format!("{error:#}"));
        if let Ok(mut last) = self.last_problem.lock() {
            if *last != problem {
                match &problem {
                    Some(problem) => tracing::warn!("Docker jobs unavailable: {problem}"),
                    None if last.is_some() => tracing::info!("Docker is available again"),
                    None => {}
                }
                last.clone_from(&problem);
            }
        }
        match result {
            Ok(backend) => vec![backend],
            // Reported as unavailable, so GridOps shows Docker and why it
            // can't be used rather than nothing at all.
            Err(_) => unavailable_backend(self).into_iter().collect(),
        }
    }
}

fn unavailable_backend(runtime: &DockerRuntime) -> Option<ObservedBackend> {
    let arch = crate::probe::architecture_name();
    serde_json::from_value(serde_json::json!({
        "local_key": "docker",
        "known_id": null,
        "domain_local_key": crate::probe::ROOT_DOMAIN,
        "runtime_kind": "docker",
        "execution_os": "linux",
        "architecture": arch,
        "readiness": "unavailable",
        "reason": "docker_unreachable",
        "runtime_identity": null,
        "capabilities": {
            "schema_version": 1,
            "runtime_kind": "docker",
            "execution_os": "linux",
            "architecture": arch,
            "supported_runners": [],
            "environments": [],
            "resources": {"cpu": "hard_limit", "memory": "hard_limit", "disk": "estimate"},
            "interactive": "unsupported",
            "docker_socket": if runtime.socket.is_some() { "requires_explicit_grant" } else { "unsupported" },
        }
    }))
    .ok()
}

async fn docker_backend(runtime: &DockerRuntime) -> anyhow::Result<ObservedBackend> {
    let platform = docker(&["version", "--format", "{{.Server.Os}}/{{.Server.Arch}}"]).await?;
    let architecture = match platform.as_str() {
        "linux/arm64" => Architecture::Arm64,
        "linux/amd64" => Architecture::X64,
        other => anyhow::bail!(
            "Docker reports {other:?}; GridOps runs Linux containers, so switch Docker Desktop to Linux containers"
        ),
    };
    let engine = docker(&["info", "--format", "{{.ID}}"]).await?;
    let arch = if architecture == Architecture::Arm64 {
        "arm64"
    } else {
        "x64"
    };
    Ok(serde_json::from_value(serde_json::json!({
        "local_key": "docker",
        "known_id": null,
        "domain_local_key": crate::probe::ROOT_DOMAIN,
        "runtime_kind": "docker",
        "execution_os": "linux",
        "architecture": arch,
        "readiness": "ready",
        "reason": null,
        "runtime_identity": format!("docker-{engine}"),
        "capabilities": {
            "schema_version": 1,
            "runtime_kind": "docker",
            "execution_os": "linux",
            "architecture": arch,
            "supported_runners": [
                {"target_kind": "github_repository", "mode": "ephemeral"},
                {"target_kind": "github_repository", "mode": "persistent"},
                {"target_kind": "github_organization", "mode": "ephemeral"},
                {"target_kind": "github_organization", "mode": "persistent"},
                // GitLab runners take one job each (D6).
                {"target_kind": "gitlab_project", "mode": "ephemeral"},
                {"target_kind": "gitlab_group", "mode": "ephemeral"}
            ],
            "environments": [],
            // Preparing pulls whatever image the platform names.
            "any_image": true,
            "resources": {"cpu": "hard_limit", "memory": "hard_limit", "disk": "estimate"},
            "interactive": "unsupported",
            "docker_socket": if runtime.socket.is_some() { "requires_explicit_grant" } else { "unsupported" },
            // `create_args` takes `in_memory_tmp_mib` (#394).
            "in_memory_tmp": true,
        }
    }))?)
}

/// Starts the created container with its stdin attached, writes the secret
/// line, and detaches once the container is running.
async fn feed_secret(id: &str, secret: &str) -> anyhow::Result<()> {
    let mut child = Command::new("docker")
        .args(["start", "--interactive", id])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("no stdin"))?;
    stdin.write_all(format!("{secret}\n").as_bytes()).await?;
    stdin.flush().await?;
    for _ in 0..50 {
        if docker(&["inspect", "-f", "{{.State.Running}}", id])
            .await
            .is_ok_and(|state| state == "true")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Give the script a moment to read the line before detaching.
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(stdin);
    let _ = child.start_kill();
    let _ = child.wait().await;
    let running = docker(&["inspect", "-f", "{{.State.Running}}", id]).await?;
    let exit = docker(&["inspect", "-f", "{{.State.ExitCode}}", id]).await?;
    anyhow::ensure!(
        running == "true" || exit == "0",
        "runner container failed to start"
    );
    Ok(())
}

/// How a GitLab runner's Start ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitlabStart {
    /// The script printed `GITLAB_READY_MARKER`: GitLab accepted the token.
    Ready,
    /// The container exited before that, with this status.
    Exited(i32),
    /// Neither within `GITLAB_START_READY_TIMEOUT_SECS`.
    NotReady,
}

/// Starts the created GitLab runner container with its stdin attached,
/// writes the token line, and waits, at most
/// `GITLAB_START_READY_TIMEOUT_SECS`, until the script says it is ready or
/// the container exits. Stdin stays attached until then, so the script has
/// read the token whatever the outcome. A refusal can end the container
/// before the token is even written: its exit status is read all the same.
async fn start_gitlab_runner(id: &str, token: &str) -> GitlabStart {
    let deadline = Instant::now() + Duration::from_secs(GITLAB_START_READY_TIMEOUT_SECS);
    let Ok(mut child) = Command::new("docker")
        .args(["start", "--interactive", id])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    else {
        return GitlabStart::NotReady;
    };
    let mut stdin = child.stdin.take();
    if let Some(input) = stdin.as_mut() {
        // A write that fails (the container already ended) is told apart by
        // the exit status below.
        let _ = input.write_all(format!("{token}\n").as_bytes()).await;
        let _ = input.flush().await;
    }
    let ending = loop {
        let state = docker(&["inspect", "-f", "{{.State.Status}} {{.State.ExitCode}}", id]).await;
        let ready = docker(&["logs", id]).await.is_ok_and(|output| {
            output
                .lines()
                .any(|line| line.trim_end() == GITLAB_READY_MARKER)
        });
        if ready {
            break GitlabStart::Ready;
        }
        if let Ok(state) = state {
            if let Some(("exited" | "dead", code)) = state.split_once(' ') {
                break GitlabStart::Exited(code.trim().parse().unwrap_or(-1));
            }
        }
        if Instant::now() >= deadline {
            break GitlabStart::NotReady;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    drop(stdin);
    let _ = child.start_kill();
    let _ = child.wait().await;
    ending
}

/// Why an exited GitLab runner ended, when the reason is the runner's own:
/// idle expiry, or a token GitLab refused after the Start (D147-2).
async fn gitlab_exit_diagnostic(id: &str) -> Option<DiagnosticReference> {
    let state = docker(&[
        "inspect",
        "-f",
        "{{.State.Running}} {{.State.ExitCode}}",
        id,
    ])
    .await
    .ok()?;
    let ("false", code) = state.split_once(' ')? else {
        return None;
    };
    match code.trim().parse::<i32>().ok()? {
        GITLAB_EXIT_IDLE_EXPIRED => diagnostic(DiagnosticCode::IdleExpired),
        GITLAB_EXIT_REGISTRATION_REFUSED => diagnostic(DiagnosticCode::RegistrationRefused),
        _ => None,
    }
}

/// A diagnostic of `code`, with a fresh id as `cleaned` makes its own.
fn diagnostic(code: DiagnosticCode) -> Option<DiagnosticReference> {
    DiagnosticId::try_new(Uuid::new_v4())
        .ok()
        .map(|id| DiagnosticReference { id, code })
}

/// Create a runner's shared folder (its work folder or its runner root) under `root`.
///
/// If the Docker daemon is ever asked to bind-mount a path that does not exist yet, it creates it
/// as root, and the agent can then no longer create folders inside it. That happens when a runner
/// that was started without the shared folder (an older agent) is told to use one. The agent owns
/// the directory that holds `root`, so it can move such a root-owned `root` aside and start a fresh
/// one. Nothing of ours can be inside it: the agent could not have created anything there.
fn create_shared_folder(root: &std::path::Path, folder: &std::path::Path) -> std::io::Result<()> {
    match std::fs::create_dir_all(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs());
            let mut aside = root.as_os_str().to_owned();
            aside.push(format!(".not-ours-{stamp}"));
            std::fs::rename(root, &aside)?;
            tracing::warn!(
                "Moved the unwritable root {} aside to {}",
                root.display(),
                std::path::Path::new(&aside).display()
            );
            std::fs::create_dir_all(folder)
        }
        other => other,
    }
}

/// A runner container's image, then the source of each of its mounts, one per line.
async fn container_mounts(id: &str) -> Option<String> {
    docker(&[
        "inspect",
        "-f",
        "{{.Config.Image}}{{\"\\n\"}}{{range .Mounts}}{{.Source}}{{\"\\n\"}}{{end}}",
        id,
    ])
    .await
    .ok()
}

/// [`parse_shared_folders_leftover_in`] with the agent's own roots and no cache's.
#[cfg(test)]
fn parse_shared_folders_leftover(inspect: &str) -> Option<(String, Vec<String>)> {
    let roots = SharedRoots::default();
    parse_shared_folders_leftover_in(inspect, &[&roots.work, &roots.runners])
}

/// The image and the shared folders of a runner container, from [`container_mounts`]. First line
/// is the image; every later line that is a direct child of one of `roots` is a folder to remove.
/// They are the work root, the runners root ([`SharedRoots`]) and the caches' per-runner roots (the
/// runner cache's `tools/runners`, #299, and the Playwright cache's `runners`, #304), never the
/// externals cache: other runners of the image share it.
fn parse_shared_folders_leftover_in(
    inspect: &str,
    roots: &[&Path],
) -> Option<(String, Vec<String>)> {
    let mut lines = inspect.lines();
    let image = lines.next()?.trim();
    let folders: Vec<String> = lines
        .map(str::trim)
        .filter(|line| {
            roots
                .iter()
                .any(|root| is_direct_child(Path::new(line), root))
        })
        .map(str::to_owned)
        .collect();
    (!image.is_empty() && !folders.is_empty()).then(|| (image.to_owned(), folders))
}

/// [`remove_shared_folder`] for each of `folders`.
async fn remove_shared_folders(folders: &[String], image: &str) {
    for folder in folders {
        remove_shared_folder(folder, image).await;
    }
}

/// Remove a runner's shared folder (work folder or runner root). An empty one (a Start that failed
/// before the runner wrote anything) is simply removed. Otherwise the runner wrote as root, so the
/// files are not the agent's to delete: a throwaway container from the runner's own image (already
/// pulled) empties it first. Best effort: a failure only leaves disk behind and must not fail the
/// runner's cleanup.
async fn remove_shared_folder(folder: &str, image: &str) {
    if std::fs::remove_dir(folder).is_ok() {
        return;
    }
    // The daemon would follow a link and empty what it leads to.
    if std::fs::symlink_metadata(folder).is_ok_and(|found| found.is_symlink()) {
        tracing::warn!("Could not remove the runner folder {folder}: it is a link");
        return;
    }
    let mount = format!("{folder}:/w");
    let mut args = throwaway_run("/bin/sh");
    args.extend(["-v", &mount, image, "-c", "find /w -mindepth 1 -delete"]);
    let emptied = docker(&args).await.is_ok();
    if !emptied || std::fs::remove_dir(folder).is_err() {
        tracing::warn!("Could not remove the runner folder {folder}");
    }
}

/// The script a throwaway container runs on a runner's folder (mounted at its `$1`) before a
/// harvest: it gives everyone read access to every file and read and search access to every folder,
/// touching only those that lack it. `find` lists links and special files but never follows or
/// matches them, so it changes nothing a link leads to, and nothing else is changed: owners, links
/// and special files stay as the job left them, for the harvest's own checks to refuse.
pub const MAKE_READABLE: &str = r#"find "$1" \( -type f ! -perm -0444 \) -exec chmod a+r {} + -o \( -type d ! -perm -0555 \) -exec chmod a+rx {} +"#;

/// Before a harvest, after `docker rm` (so no process of the job can still swap a file for a
/// link): makes everything in the runner's `folder` readable by the agent with a throwaway
/// container of the runner's own `image` running [`MAKE_READABLE`]. The job ran as another user
/// (pl-runner's `runner`, or root) and may leave files only that user can read: Playwright 1.63
/// unpacks Chromium's `deb.deps` and `rpm.deps` with mode 0600, and the harvest refuses, whole, an
/// install holding a file the agent cannot read. Best effort: on a failure the harvest refuses as
/// before.
async fn make_readable(folder: &Path, image: &str, cache: &str) {
    if !is_real_dir(folder) {
        return;
    }
    let mount = format!("type=bind,src={},dst=/w", folder.display());
    let mut args = throwaway_run("/bin/sh");
    // As root whatever the image's own user (GitHub's image runs as `runner`): with FOWNER it
    // may change the mode of a file it does not own.
    args.extend([
        "--user",
        "0",
        "--mount",
        &mount,
        image,
        "-c",
        MAKE_READABLE,
        "sh",
        "/w",
    ]);
    if let Err(error) = docker(&args).await {
        tracing::warn!(
            "{cache}: could not make {} readable before its harvest: {error:#}",
            folder.display()
        );
    }
}

/// The start of every throwaway container's `docker run` (the ones that empty a runner folder or
/// the package cache, and the package cache's integrity pass): removed when it ends, from an
/// image already pulled, with no network, only the capabilities that let root act on files it
/// does not own, `entrypoint` as its program, and no runner label.
fn throwaway_run(entrypoint: &str) -> Vec<&str> {
    vec![
        "run",
        "--rm",
        "--pull=never",
        "--network",
        "none",
        "--cap-drop",
        "ALL",
        "--cap-add",
        "DAC_OVERRIDE",
        "--cap-add",
        "FOWNER",
        "--entrypoint",
        entrypoint,
    ]
}

/// Why a Prepare or a Start refuses, and how it answers. `reason` names what is missing or failed
/// (the image, the path); the caller logs it.
#[derive(Debug)]
struct Refusal {
    code: FailureCode,
    retryable: bool,
    reason: String,
}

impl Refusal {
    /// The image or the host is set up so that no retry can help.
    const fn configuration(reason: String) -> Self {
        Self {
            code: FailureCode::Configuration,
            retryable: false,
            reason,
        }
    }

    /// Docker or the disk failed; a retry may succeed.
    const fn runtime(reason: String) -> Self {
        Self {
            code: FailureCode::Runtime,
            retryable: true,
            reason,
        }
    }

    /// Logs the reason and answers the failure.
    fn answer(self) -> HelperResponse {
        tracing::warn!("{}", self.reason);
        failed(self.code, self.retryable)
    }
}

/// What a Start of a GitHub runner launches.
struct NewRunner<'a> {
    name: &'a str,
    environment: PreparedEnvironmentId,
    prepared: &'a PrepareEnvironment,
    /// Whether it shares the Docker socket ([`uses_externals_cache`]).
    shared: bool,
    /// The line written to its stdin.
    secret: &'a str,
    env: &'a [String],
}

/// Why a runner's container is not running.
enum NotLaunched {
    /// The image, the host or a cache refuses the Start, wherever the work folder is.
    Refused(Refusal),
    /// Docker did not create or start the container, or its work folder could not be put in
    /// memory (#414), and why. With the folder in memory, the Start is tried again on disk.
    Failed(String),
}

impl From<Refusal> for NotLaunched {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// After a launch that failed: removes the folder in memory, with whatever Docker made of the
/// runner's container, and the shared `folders`.
async fn discard_launch(in_memory: Option<Folder>, folders: &[String], image: &str) {
    if let Some(folder) = in_memory {
        folder.discard_with_runner().await;
    }
    remove_shared_folders(folders, image).await;
}

/// Whether a runner keeps its job files and its runner at host paths: a GitHub runner (or a fix
/// sandbox, which starts as one) whose jobs share the host's Docker socket. Prepare fills the
/// externals cache and Start requires it on exactly this condition.
fn uses_externals_cache(request: &HelperRequest, prepared: &PrepareEnvironment) -> bool {
    request.docker_socket && !prepared.target.is_gitlab()
}

/// The folder name of an image's externals cache: the image id (`{{.Id}}`) without its `sha256:`
/// prefix, which must leave a non-empty run of lowercase hex. So the name is always one plain
/// path component (never `.`, `..`, or anything with a `/` or `:`), and never ends in `.partial`
/// as a fill's staging folder does. Any other id has no cache name.
fn externals_cache_name(image_id: &str) -> Option<String> {
    let hex = image_id.strip_prefix("sha256:")?;
    (!hex.is_empty()
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| hex.to_owned())
}

/// Start's check: the externals cache of the image id Start resolved, which Prepare must have
/// filled. Missing (or an id with no cache name) is `Runtime, true`: a new Prepare fills it.
fn externals_cache(cache_root: &Path, image_id: &str) -> Result<PathBuf, Refusal> {
    let Some(name) = externals_cache_name(image_id) else {
        return Err(Refusal::runtime(format!(
            "Docker gave the image id {image_id}, which names no externals cache under {}",
            cache_root.display()
        )));
    };
    let cache = cache_root.join(name);
    if is_real_dir(&cache) {
        Ok(cache)
    } else {
        Err(Refusal::runtime(format!(
            "No externals cache for the image {image_id} at {}: the runner's container jobs could not find node, so it is not started",
            cache.display()
        )))
    }
}

/// What the socket branch of a GitHub Start adds to `docker create`: the socket; the work folder
/// and the runner root, each at its own path; the image's externals cache read-only at its own
/// path, with `--mount` because `-v` would make the daemon create a missing source; the variables
/// that tell the runner script where each is; and the tool cache in the work folder, so `/__t` is
/// the runner's own rather than the image's `/opt/hostedtoolcache`, which exists only inside the
/// runner container.
fn shared_socket_args(
    socket: &str,
    work: &Path,
    runner_root: &Path,
    externals: &Path,
) -> Vec<String> {
    let bind = ["-v".into(), format!("{0}:{0}", work.display())];
    socket_args(socket, bind, work, runner_root, externals)
}

/// [`shared_socket_args`] with `work_mount` as the mount of the work folder.
fn socket_args(
    socket: &str,
    [work_flag, work_mount]: [String; 2],
    work: &Path,
    runner_root: &Path,
    externals: &Path,
) -> Vec<String> {
    let (work, root, externals) = (work.display(), runner_root.display(), externals.display());
    let tools = format!("{work}/_tool");
    vec![
        "-v".into(),
        format!("{socket}:/var/run/docker.sock"),
        work_flag,
        work_mount,
        "-v".into(),
        format!("{root}:{root}"),
        "--mount".into(),
        format!("type=bind,source={externals},target={externals},readonly"),
        "-e".into(),
        format!("GRIDOPS_RUNNER_WORK={work}"),
        "-e".into(),
        format!("GRIDOPS_RUNNER_ROOT={root}"),
        "-e".into(),
        format!("GRIDOPS_RUNNER_EXTERNALS={externals}"),
        "-e".into(),
        format!("RUNNER_TOOL_CACHE={tools}"),
        "-e".into(),
        format!("AGENT_TOOLSDIRECTORY={tools}"),
    ]
}

/// The setup a runner sharing the socket runs right after reading its secret, in the main shell,
/// before `config.sh` or `run.sh`.
///
/// The runner gives job containers its own install root's `externals` as `/__e`, and the daemon
/// resolves that path on the host. So the runner runs from its runner root, at the same path on
/// the host: a copy of the image's runner directory (the image's working directory, `$PWD` here;
/// every entry, dot-entries included; `bin` is copied, not linked) whose `externals` is a link to
/// the image's externals cache, which the host kernel follows when the daemon mounts it. The runner applies its root's `.env` over
/// its environment, so any tool-cache line the image's `.env` has is replaced by the work folder's
/// `_tool`. Only `cp`, `ln`, `grep`, `mv` and `printf` are used, as in GNU and BSD userlands.
const SHARED_RUNNER_ROOT_SETUP: &str = r#"gridops_image_dir=$PWD
for gridops_entry in "$gridops_image_dir"/* "$gridops_image_dir"/.[!.]* "$gridops_image_dir"/..?*; do
  [ -e "$gridops_entry" ] || [ -L "$gridops_entry" ] || continue
  [ "${gridops_entry##*/}" = externals ] && continue
  cp -a "$gridops_entry" "$GRIDOPS_RUNNER_ROOT/"
done
ln -sfn "$GRIDOPS_RUNNER_EXTERNALS" "$GRIDOPS_RUNNER_ROOT/externals"
gridops_env=$GRIDOPS_RUNNER_ROOT/.env
if [ -f "$gridops_env" ]; then
  grep -v -e '^RUNNER_TOOL_CACHE=' -e '^AGENT_TOOLSDIRECTORY=' "$gridops_env" > "$gridops_env.gridops" || true
  mv "$gridops_env.gridops" "$gridops_env"
fi
printf 'RUNNER_TOOL_CACHE=%s\nAGENT_TOOLSDIRECTORY=%s\n' "$RUNNER_TOOL_CACHE" "$RUNNER_TOOL_CACHE" >> "$gridops_env"
cd "$GRIDOPS_RUNNER_ROOT"
"#;

/// The whole script a GitHub runner container runs with `/bin/bash -lc`: read the secret from
/// stdin, then register (persistent) and run. A runner sharing the socket (`shared`) first moves
/// into its runner root ([`SHARED_RUNNER_ROOT_SETUP`]); any other runs in the image's directory.
fn github_runner_script(mode: RunnerMode, shared: bool) -> String {
    runner_script(mode, if shared { SHARED_RUNNER_ROOT_SETUP } else { "" })
}

/// [`github_runner_script`] of a runner sharing the socket whose work folder is in memory: it also
/// records its memory peak as it exits (#418).
fn in_memory_runner_script(mode: RunnerMode) -> String {
    runner_script(mode, &(record_memory_peak() + SHARED_RUNNER_ROOT_SETUP))
}

/// The script with `root` between reading the secret and registering.
fn runner_script(mode: RunnerMode, root: &str) -> String {
    match mode {
        RunnerMode::Ephemeral => instrumented_runner_script(
            &[
                "set -euo pipefail\nIFS= read -r S\n[ -n \"$S\" ]\n",
                root,
                "runner_args=(--jitconfig \"$S\")\nunset S",
            ]
            .concat(),
            "./run.sh \"${runner_args[@]}\"",
        ),
        RunnerMode::Persistent => instrumented_runner_script(
            &[
                "set -euo pipefail\nIFS= read -r S\n",
                root,
                "args=(--unattended --url \"$GRIDOPS_REGISTRATION_URL\" --token \"$S\" --name \"$GRIDOPS_RUNNER_NAME\" --labels \"$GRIDOPS_RUNNER_LABELS\" --work \"${GRIDOPS_RUNNER_WORK:-_work}\" --replace --disableupdate)\nif [ -n \"${GRIDOPS_RUNNER_GROUP:-}\" ]; then args+=(--runnergroup \"$GRIDOPS_RUNNER_GROUP\"); fi\n./config.sh \"${args[@]}\"\nunset S",
            ]
            .concat(),
            "./run.sh",
        ),
    }
}

/// Where a runner sharing the socket keeps its folders and finds its image's externals cache.
struct SharedPaths {
    work_root: PathBuf,
    work: PathBuf,
    runners_root: PathBuf,
    runner_root: PathBuf,
    cache_root: PathBuf,
}

/// The parents of those folders: the agent's own, under its `StateDirectory`, unless a test gives
/// others.
struct SharedRoots {
    work: PathBuf,
    runners: PathBuf,
    externals: PathBuf,
}

impl Default for SharedRoots {
    fn default() -> Self {
        use gridops_core::fleet::{EXTERNALS_CACHE_ROOT, SHARED_RUNNERS_ROOT, SHARED_WORK_ROOT};
        Self {
            work: SHARED_WORK_ROOT.into(),
            runners: SHARED_RUNNERS_ROOT.into(),
            externals: EXTERNALS_CACHE_ROOT.into(),
        }
    }
}

impl SharedRoots {
    /// The paths of one environment, as `shared_work_folder` and `shared_runner_root` name them.
    fn of(&self, environment: PreparedEnvironmentId) -> SharedPaths {
        SharedPaths {
            work_root: self.work.clone(),
            work: self.work.join(environment.to_string()),
            runners_root: self.runners.clone(),
            runner_root: self.runners.join(environment.to_string()),
            cache_root: self.externals.clone(),
        }
    }
}

/// What the socket branch of Start gives the runner container.
struct SharedRunner {
    /// The image id the cache was found for: the container is created from it, not the tag.
    image_id: String,
    /// [`shared_socket_args`].
    args: Vec<String>,
    /// The folders created for the runner, to remove if it never starts.
    folders: Vec<String>,
}

/// The socket branch of Start, in this order: resolve the image's id (never reusing Prepare's),
/// check its externals cache, and only then create the work folder and the runner root, so a
/// missing cache leaves nothing behind (`Runtime, true`). Only the folders this Start created are
/// its to remove: one already there may be a live runner's (a repeated Start whose first look for
/// the container got no answer).
async fn shared_runner(
    socket: &str,
    image: &str,
    paths: &SharedPaths,
) -> Result<SharedRunner, Refusal> {
    let (image_id, cache) = resolve_externals(image, paths).await?;
    let work_made = !exists(&paths.work);
    create_shared_folder(&paths.work_root, &paths.work).map_err(|error| {
        Refusal::configuration(format!(
            "Could not create the runner work folder {}: {error}",
            paths.work.display()
        ))
    })?;
    let root_made = match create_runner_root(paths) {
        Ok(made) => made,
        Err(refusal) => {
            if work_made {
                let _ = std::fs::remove_dir(&paths.work);
            }
            return Err(refusal);
        }
    };
    Ok(SharedRunner {
        args: shared_socket_args(socket, &paths.work, &paths.runner_root, &cache),
        folders: [(work_made, &paths.work), (root_made, &paths.runner_root)]
            .into_iter()
            .filter(|(made, _)| *made)
            .map(|(_, folder)| folder.display().to_string())
            .collect(),
        image_id,
    })
}

/// Whether anything, a link included, is at `path`.
fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// [`shared_runner`] with the work folder in memory (#414): the same, but for the work folder,
/// which is the volume of the [`Folder`] it also answers.
async fn shared_runner_in_memory(
    socket: &str,
    image: &str,
    paths: &SharedPaths,
    environment: PreparedEnvironmentId,
    admission: &Admission,
) -> Result<(SharedRunner, Folder), NotLaunched> {
    let (image_id, cache) = resolve_externals(image, paths).await?;
    let root_made = create_runner_root(paths)?;
    let made = Folder::make(
        environment,
        &paths.work_root,
        admission,
        &image_id,
        &paths.runner_root,
    )
    .await;
    let folder = match made {
        Ok(folder) => folder,
        Err(error) => {
            if root_made {
                let _ = std::fs::remove_dir(&paths.runner_root);
            }
            return Err(error);
        }
    };
    let runner = SharedRunner {
        args: socket_args(
            socket,
            folder.mount(),
            &paths.work,
            &paths.runner_root,
            &cache,
        ),
        folders: if root_made {
            vec![paths.runner_root.display().to_string()]
        } else {
            Vec::new()
        },
        image_id,
    };
    Ok((runner, folder))
}

/// The id of `image`, and its externals cache, which Prepare must have filled.
async fn resolve_externals(image: &str, paths: &SharedPaths) -> Result<(String, PathBuf), Refusal> {
    let image_id = docker(&["image", "inspect", "-f", "{{.Id}}", image])
        .await
        .map_err(|error| {
            Refusal::runtime(format!(
                "Docker could not resolve the image {image} to find its externals cache: {error:#}"
            ))
        })?;
    let cache = externals_cache(&paths.cache_root, &image_id)?;
    Ok((image_id, cache))
}

/// Creates the runner root, answering whether it was not there before.
fn create_runner_root(paths: &SharedPaths) -> Result<bool, Refusal> {
    let made = !exists(&paths.runner_root);
    create_shared_folder(&paths.runners_root, &paths.runner_root)
        .map(|()| made)
        .map_err(|error| {
            Refusal::configuration(format!(
                "Could not create the runner root {}: {error}",
                paths.runner_root.display()
            ))
        })
}

/// The configuration of an image that matters to its externals cache.
#[derive(Deserialize)]
struct ImageConfig {
    #[serde(rename = "WorkingDir", default)]
    working_dir: Option<String>,
}

impl DockerRuntime {
    /// Prepare's fill of the externals cache of `image` under `cache_root`, once per image id:
    /// `<cache_root>/<externals_cache_name>`, holding the image's `<working dir>/externals`.
    ///
    /// The files come out with `docker create` + `docker cp` + `docker rm`, so the agent owns them,
    /// into a `<name>.partial` staging folder that is renamed into place only when complete. The
    /// fill container is named `gridops-externals-<name>` (a leftover from a crash is removed
    /// first), carries no runner label, is never started, and is removed on every path.
    ///
    /// An `externals` that is itself a symlink is **followed** (`docker cp -L`): the cache holds
    /// the real files. Links inside it are kept as links, and any that is absolute or does not
    /// resolve inside the cache refuses the image (`Configuration, false`), so the cache never
    /// holds a dangling link.
    ///
    /// After a new fill, caches whose image Docker says is gone, and staging left by a crashed
    /// fill, are removed (still under the lock). Failures: an image without a working directory,
    /// an `externals` there, or with a link out of it, and a folder the agent may not create, are
    /// `Configuration, false`; Docker and other IO errors are `Runtime, true`.
    async fn fill_externals_cache(
        &self,
        cache_root: &Path,
        image: &str,
    ) -> Result<PathBuf, Refusal> {
        let _guard = self.externals_lock.lock().await;
        let inspect = docker(&["image", "inspect", "-f", "{{.Id}} {{json .Config}}", image])
            .await
            .map_err(|error| {
                Refusal::runtime(format!(
                    "Docker could not inspect the image {image} to fill its externals cache under {}: {error:#}",
                    cache_root.display()
                ))
            })?;
        let (id, config) = inspect
            .split_once(' ')
            .unwrap_or((inspect.as_str(), "null"));
        let Some(name) = externals_cache_name(id) else {
            return Err(Refusal::runtime(format!(
                "Docker gave the image {image} the id {id}, which names no externals cache under {}",
                cache_root.display()
            )));
        };
        let target = cache_root.join(&name);
        if is_real_dir(&target) {
            return Ok(target);
        }
        let working_dir = serde_json::from_str::<Option<ImageConfig>>(config)
            .ok()
            .flatten()
            .and_then(|config| config.working_dir)
            .filter(|dir| dir.starts_with('/'))
            .map(|dir| dir.trim_end_matches('/').to_owned());
        let Some(working_dir) = working_dir else {
            return Err(Refusal::configuration(format!(
                "The image {image} ({id}) has no working directory, so its runner's externals cannot be found for the cache {}",
                target.display()
            )));
        };
        let staging = cache_root.join(format!("{name}.partial"));
        let filled = fill_staging(image, id, &name, &working_dir, cache_root, &staging).await;
        let placed = match filled {
            Ok(externals) => tokio::fs::rename(&externals, &target)
                .await
                .map_err(|error| {
                    Refusal::runtime(format!(
                        "Could not move the externals of the image {image} into {}: {error}",
                        target.display()
                    ))
                }),
            Err(refusal) => Err(refusal),
        };
        let _ = remove_tree(&staging).await;
        placed?;
        tracing::info!(
            "Filled the externals cache {} from the image {image}",
            target.display()
        );
        sweep_externals_caches(cache_root, &name).await;
        Ok(target)
    }
}

/// Copies the image's `<working_dir>/externals` to `<staging>/externals` and checks it, answering
/// that path. See [`DockerRuntime::fill_externals_cache`].
async fn fill_staging(
    image: &str,
    id: &str,
    name: &str,
    working_dir: &str,
    cache_root: &Path,
    staging: &Path,
) -> Result<PathBuf, Refusal> {
    let source = format!("{working_dir}/externals");
    let docker_failed = |step: &str, error: &dyn std::fmt::Display| {
        Refusal::runtime(format!(
            "Could not fill the externals cache {} from the image {image} ({id}): {step}: {error}",
            staging.display()
        ))
    };
    // Created before anything else, so a folder the agent may not create is told apart from a
    // Docker error.
    let created = async {
        tokio::fs::create_dir_all(cache_root).await?;
        remove_tree(staging).await?;
        tokio::fs::create_dir(staging).await
    };
    if let Err(error) = created.await {
        let reason = format!(
            "Could not create the externals cache folder {} for the image {image} ({id}): {error}",
            staging.display()
        );
        return Err(if error.kind() == std::io::ErrorKind::PermissionDenied {
            Refusal::configuration(reason)
        } else {
            Refusal::runtime(reason)
        });
    }
    let container = format!("gridops-externals-{name}");
    docker(&["rm", "-f", &container]).await.map_err(|error| {
        docker_failed("removing a leftover fill container", &format!("{error:#}"))
    })?;
    docker(&[
        "create",
        "--name",
        &container,
        "--entrypoint",
        "",
        id,
        "true",
    ])
    .await
    .map_err(|error| docker_failed("creating the fill container", &format!("{error:#}")))?;
    let externals = staging.join("externals");
    let copied = docker(&[
        "cp",
        "-L",
        &format!("{container}:{source}"),
        &externals.display().to_string(),
    ])
    .await;
    let removed = docker(&["rm", "-f", &container]).await;
    if let Err(error) = copied {
        let message = format!("{error:#}");
        return Err(
            if message
                .to_ascii_lowercase()
                .contains("could not find the file")
            {
                Refusal::configuration(format!(
                    "The image {image} ({id}) has no {source}, so it cannot run container jobs on a runner sharing the Docker socket"
                ))
            } else {
                docker_failed("copying its externals", &message)
            },
        );
    }
    removed.map_err(|error| docker_failed("removing the fill container", &format!("{error:#}")))?;
    if !is_real_dir(&externals) {
        return Err(Refusal::configuration(format!(
            "The image {image} ({id}) has a {source} that is not a folder"
        )));
    }
    let checked = externals.clone();
    match tokio::task::spawn_blocking(move || link_out_of(&checked)).await {
        Ok(Ok(None)) => Ok(externals),
        Ok(Ok(Some(link))) => Err(Refusal::configuration(format!(
            "The image {image} ({id}) has a link in {source} that does not resolve inside it ({}), so its externals cannot be cached",
            link.display()
        ))),
        Ok(Err(error)) => Err(docker_failed("checking its links", &error)),
        Err(error) => Err(docker_failed("checking its links", &error)),
    }
}

/// After a fill of `kept`: remove every staging folder, and every cache whose image Docker says is
/// no longer in the local store. A cache whose image Docker could not be asked about stays, as
/// does anything that is not a cache name.
async fn sweep_externals_caches(cache_root: &Path, kept: &str) {
    let Ok(entries) = std::fs::read_dir(cache_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == kept {
            continue;
        }
        let stale = if name.ends_with(".partial") {
            true
        } else if let Some(hex) = externals_cache_name(&format!("sha256:{name}")) {
            // Plain `inspect`, whose "no such object" `missing` recognises.
            matches!(
                docker(&["inspect", "-f", "{{.Id}}", &format!("sha256:{hex}")]).await,
                Err(error) if missing(&error)
            )
        } else {
            false
        };
        if stale {
            match remove_tree(&entry.path()).await {
                Ok(()) => tracing::info!(
                    "Removed the stale externals cache {}",
                    entry.path().display()
                ),
                Err(error) => tracing::warn!(
                    "Could not remove the stale externals cache {}: {error}",
                    entry.path().display()
                ),
            }
        }
    }
}

/// How long the registry has to say which image a tag names before the
/// copy here serves (#318). Asking takes a manifest request, well under a
/// second on a working link; a registry out of reach hangs it.
const REGISTRY_CHECK_LIMIT: Duration = Duration::from_secs(10);
/// How long a pull may take while a copy of the image is here to fall back
/// on, so a slow or stalled registry can't hold the prepare, and the starts
/// queued behind it on the machine, for the ten minutes any `docker` call
/// may take.
const PULL_WITH_FALLBACK_LIMIT: Duration = Duration::from_mins(3);
/// How long any other `docker` call may take.
const DOCKER_LIMIT: Duration = Duration::from_mins(10);

/// Makes `image` ready to run, pulling it only when needed (#318). Every
/// prepare used to pull, which over the lossy host's link took 9 to 56 s even when
/// nothing had changed. Now:
///
/// - an image named by its digest that is here is used as it is: it can't
///   have changed;
/// - an image here whose digest (`RepoDigests`) is the one the registry has
///   under the tag is used as it is;
/// - with the registry out of reach ([`REGISTRY_CHECK_LIMIT`]), the copy
///   here serves;
/// - otherwise the image is pulled, within [`PULL_WITH_FALLBACK_LIMIT`]
///   when a copy is here to fall back on, as before.
///
/// Answers whether an image is ready. The registry's digest comes from
/// `docker buildx imagetools inspect`, or `docker manifest inspect -v` where
/// buildx is missing, both through Docker's own registry credentials.
async fn ensure_image(image: &str) -> bool {
    let here = local_digests(image).await;
    if let Some(digests) = &here {
        if image.contains('@') {
            return true;
        }
        match registry_digest(image).await {
            RegistryDigest::Known(remote) if digests.contains(&remote) => return true,
            RegistryDigest::Unreachable => {
                tracing::warn!(
                    image,
                    "The registry did not answer within {}s; using the copy of the image here",
                    REGISTRY_CHECK_LIMIT.as_secs()
                );
                return true;
            }
            RegistryDigest::Known(_) | RegistryDigest::Unknown => {}
        }
    }
    let limit = if here.is_some() {
        PULL_WITH_FALLBACK_LIMIT
    } else {
        DOCKER_LIMIT
    };
    match docker_within(limit, &["pull", image]).await {
        Ok(_) => true,
        Err(error) if here.is_some() => {
            tracing::warn!(
                image,
                "Could not pull the image ({error:#}); using the copy here"
            );
            true
        }
        Err(_) => false,
    }
}

/// The digests the copy of `image` here was pulled by, `None` when there is
/// no copy here. A copy built here, never pulled, has none.
async fn local_digests(image: &str) -> Option<Vec<String>> {
    let output = docker(&[
        "image",
        "inspect",
        "--format",
        "{{json .RepoDigests}}",
        image,
    ])
    .await
    .ok()?;
    let references = serde_json::from_str::<Vec<String>>(&output).unwrap_or_default();
    Some(
        references
            .iter()
            .filter_map(|reference| reference.split_once('@'))
            .map(|(_, digest)| digest.to_owned())
            .collect(),
    )
}

/// What the registry says a tag names.
enum RegistryDigest {
    /// The digest of the image, or of the index, under the tag.
    Known(String),
    /// The registry did not answer within [`REGISTRY_CHECK_LIMIT`].
    Unreachable,
    /// It answered, or the command failed, without a digest to compare.
    Unknown,
}

async fn registry_digest(image: &str) -> RegistryDigest {
    let timed_out = |error: &anyhow::Error| error.is::<tokio::time::error::Elapsed>();
    match docker_within(
        REGISTRY_CHECK_LIMIT,
        &[
            "buildx",
            "imagetools",
            "inspect",
            "--format",
            "{{json .Manifest}}",
            image,
        ],
    )
    .await
    {
        Ok(output) => {
            return json_digest(&output, &["digest"])
                .map_or(RegistryDigest::Unknown, RegistryDigest::Known);
        }
        Err(error) if timed_out(&error) => return RegistryDigest::Unreachable,
        Err(_) => {}
    }
    // No buildx: the CLI's own manifest command. Its verbose form gives one
    // platform's descriptor, or a list of them for a multi-platform tag,
    // which names no digest to compare and so pulls, as before.
    match docker_within(REGISTRY_CHECK_LIMIT, &["manifest", "inspect", "-v", image]).await {
        Ok(output) => json_digest(&output, &["Descriptor", "digest"])
            .map_or(RegistryDigest::Unknown, RegistryDigest::Known),
        Err(error) if timed_out(&error) => RegistryDigest::Unreachable,
        Err(_) => RegistryDigest::Unknown,
    }
}

/// The `sha256:` digest at `path` in a JSON object.
fn json_digest(output: &str, path: &[&str]) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(output).ok()?;
    let digest = path
        .iter()
        .try_fold(&value, |value, key| value.get(key))?
        .as_str()?;
    digest.starts_with("sha256:").then(|| digest.to_owned())
}

async fn docker(args: &[&str]) -> anyhow::Result<String> {
    docker_within(DOCKER_LIMIT, args).await
}

/// Runs `docker` with `args`, killing it after `limit`; the error is then a
/// [`tokio::time::error::Elapsed`].
async fn docker_within(limit: Duration, args: &[&str]) -> anyhow::Result<String> {
    let output = tokio::time::timeout(
        limit,
        Command::new("docker")
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await?
    .map_err(|error| {
        anyhow::anyhow!(
            "couldn't run `docker` ({error}); is Docker installed and on this user's PATH?"
        )
    })?;
    anyhow::ensure!(
        output.status.success(),
        "`docker {}` failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Whether a failed `docker` call failed because the object doesn't exist.
fn missing(error: &anyhow::Error) -> bool {
    let message = error.to_string().to_ascii_lowercase();
    ["no such object", "no such container", "no such volume"]
        .iter()
        .any(|absent| message.contains(absent))
}

fn started(start: &StartRunner, id: String) -> HelperResponse {
    let Ok(object_id) = UpstreamText::new(id) else {
        return failed(FailureCode::Runtime, false);
    };
    succeeded(SuccessEvidence::RunnerStarted {
        prepared_environment_id: start.prepared_environment_id,
        execution_profile_id: start.execution_profile_id,
        profile_revision: start.profile_revision,
        local_identity: LocalResourceIdentity::Docker { object_id },
    })
}

/// `Cleaned` for the runtime object `resource`, now gone, or, with `None`,
/// for a placement of which nothing exists, so no object is named (#331).
pub(crate) fn cleaned(resource: Option<&LocalResourceIdentity>) -> HelperResponse {
    let (Ok(now), Ok(absence), Ok(exclusion)) = (
        WireTimestamp::from_millis(gridops_core::now_millis()),
        DiagnosticId::try_new(Uuid::new_v4()),
        DiagnosticId::try_new(Uuid::new_v4()),
    ) else {
        return failed(FailureCode::Runtime, true);
    };
    succeeded(SuccessEvidence::Cleaned {
        local_identity: resource.cloned(),
        local_absence: LocalAbsenceClaim {
            resource: resource.cloned(),
            observed_at: now,
            evidence: DiagnosticReference {
                id: absence,
                code: DiagnosticCode::Runtime,
            },
        },
        delayed_start_exclusion: DelayedStartExclusionClaim {
            resource: resource.cloned(),
            excluded_at: now,
            evidence: DiagnosticReference {
                id: exclusion,
                code: DiagnosticCode::Runtime,
            },
        },
    })
}

fn succeeded(evidence: SuccessEvidence) -> HelperResponse {
    HelperResponse::Succeeded {
        evidence: Box::new(evidence),
    }
}

const fn failed(code: FailureCode, retryable: bool) -> HelperResponse {
    failed_because(code, retryable, None)
}

const fn failed_because(
    code: FailureCode,
    retryable: bool,
    diagnostic: Option<DiagnosticReference>,
) -> HelperResponse {
    HelperResponse::Failed {
        code,
        retryable,
        diagnostic,
    }
}

#[cfg(test)]
mod externals_tests;

#[cfg(test)]
mod shared_folder_tests {
    use super::{create_shared_folder, parse_shared_folders_leftover};

    #[test]
    fn finds_the_image_and_the_shared_folder() {
        let inspect = "harbor.example/pl-runner:1.70.4\n/var/run/docker.sock\n/var/lib/gridops-agent/work/0a1b\n";
        assert_eq!(
            parse_shared_folders_leftover(inspect),
            Some((
                "harbor.example/pl-runner:1.70.4".to_owned(),
                vec!["/var/lib/gridops-agent/work/0a1b".to_owned()]
            ))
        );
    }

    /// #126 item 5: Cleanup finds the runner root beside the work folder, and never the externals
    /// cache, which every runner of the image shares.
    #[test]
    fn finds_the_work_folder_and_the_runner_root_but_never_the_externals_cache() {
        let inspect = "harbor.example/pl-runner:1.70.4\n/var/run/docker.sock\n/var/lib/gridops-agent/work/0a1b\n/var/lib/gridops-agent/runners/0a1b\n/var/lib/gridops-agent/externals/2f529cfa\n";
        let found = parse_shared_folders_leftover(inspect).map(|(image, mut folders)| {
            folders.sort();
            (image, folders)
        });
        assert_eq!(
            found,
            Some((
                "harbor.example/pl-runner:1.70.4".to_owned(),
                vec![
                    "/var/lib/gridops-agent/runners/0a1b".to_owned(),
                    "/var/lib/gridops-agent/work/0a1b".to_owned(),
                ]
            ))
        );
    }

    #[test]
    fn a_runner_without_a_shared_folder_has_nothing_to_remove() {
        assert_eq!(
            parse_shared_folders_leftover("img\n/var/run/docker.sock\n"),
            None
        );
        assert_eq!(
            parse_shared_folders_leftover("img\n/var/lib/gridops-agent/externals/2f529cfa\n"),
            None
        );
        assert_eq!(parse_shared_folders_leftover(""), None);
    }

    #[test]
    fn only_a_direct_child_of_the_work_or_runners_root_is_ever_removed() {
        for source in [
            "/var/lib/gridops-agent/work",
            "/var/lib/gridops-agent/work/",
            "/var/lib/gridops-agent/work/a/b",
            "/var/lib/gridops-agent/work/..",
            "/var/lib/gridops-agent/workaround/x",
            "/var/lib/gridops-agent/runners",
            "/var/lib/gridops-agent/runners/",
            "/var/lib/gridops-agent/runners/a/b",
            "/var/lib/gridops-agent/runners/..",
            "/var/lib/gridops-agent/runnersx/a",
            "/var/lib/gridops-agent/externals/2f529cfa",
            "/var/lib/gridops-agent",
            "/etc",
        ] {
            assert_eq!(
                parse_shared_folders_leftover(&format!("img\n{source}\n")),
                None,
                "{source}"
            );
        }
    }
    #[test]
    fn creates_the_folder_under_a_fresh_root() -> std::io::Result<()> {
        let dir_temp = scratch_dir("fresh")?;
        let dir = dir_temp.path();
        let root = dir.join("work");
        let work = root.join("env1");
        create_shared_folder(&root, &work)?;
        assert!(work.is_dir());
        Ok(())
    }

    #[test]
    fn moves_an_unwritable_root_aside_and_starts_a_fresh_one() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir_temp = scratch_dir("foreign")?;
        let dir = dir_temp.path();
        let root = dir.join("work");
        std::fs::create_dir_all(&root)?;
        // A root nobody can write to stands in for one the Docker daemon created as root.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555))?;
        if std::fs::create_dir(root.join("probe")).is_ok() {
            // Running as root: permissions do not apply, so there is nothing to move aside.
            return Ok(());
        }
        let work = root.join("env1");
        create_shared_folder(&root, &work)?;
        assert!(work.is_dir());
        let mut aside = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.starts_with("work.not-ours-") {
                aside.push(name);
            }
        }
        assert_eq!(aside.len(), 1, "{aside:?}");
        for name in &aside {
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    /// A fresh folder, removed when the answer drops. The unwritable root a test leaves is
    /// empty, so its parent can still remove it.
    fn scratch_dir(tag: &str) -> std::io::Result<tempfile::TempDir> {
        tempfile::Builder::new()
            .prefix(&format!("gridops-work-{tag}-"))
            .tempdir()
    }
}
