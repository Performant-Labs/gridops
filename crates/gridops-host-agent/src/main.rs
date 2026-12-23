//! Command-line entry point.
//!
//! - `gridops-host-agent` (no arguments, in a terminal) enrolls the machine if
//!   it isn't enrolled yet, asking for anything missing, then runs.
//! - `gridops-host-agent enroll [--replace] [--no-start]` enrolls with a
//!   one-time code from `GRIDOPS_ENROLLMENT_CODE` or a prompt, so it never
//!   appears in a process list. `--replace` takes a recovery code for an
//!   already enrolled machine; `--no-start` skips offering to run it (the
//!   installer starts a service instead).
//! - `gridops-host-agent run` keeps the fleet session open.
//! - `gridops-host-agent helper <socket>` runs the privileged runtime helper.
//! - `gridops-host-agent probe` prints what this host would report.
//!
//! The `GridOps` address given at enrollment is saved in the state directory,
//! so `run` needs no configuration. Optional settings: `GRIDOPS_FLEET_URL`
//! (overrides the saved address), `GRIDOPS_AGENT_STATE_DIR` (default
//! `~/.gridops/host-agent`), `GRIDOPS_AGENT_NAME` (defaults to the hostname),
//! `GRIDOPS_AGENT_HELPER_SOCKET` (use a separate privileged helper; otherwise
//! the runtime runs in-process), `GRIDOPS_AGENT_DOCKER_NETWORK` and
//! `GRIDOPS_AGENT_DOCKER_SOCKET` (share this socket with profiles granted
//! Docker access), `GRIDOPS_AGENT_GIT_CACHE_LISTEN` (an address this
//! machine's runner containers reach, such as the docker0 gateway: turns on
//! the Git cache, which `run` serves there from `git-cache` in the state
//! directory), `GRIDOPS_AGENT_GIT_CACHE_MAX_GB` (its size limit, default
//! 20), `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB` (the memory the checks of
//! its mirrors' history may put their copies in instead of on disk, default
//! 0, off), `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` (the longest a job's
//! fetch waits for its mirror's refresh before it goes to GitHub, default
//! 60), `GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS` and
//! `GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS` (how often the mirrors jobs
//! used within the window are warmed, default 180, and the window, default
//! 3600; 0 turns the warm-up off), `GRIDOPS_AGENT_GIT_CACHE_APP_ID`,
//! `GRIDOPS_AGENT_GIT_CACHE_APP_INSTALLATION_ID` and
//! `GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE` (all or none: a GitHub App, its
//! installation and the path of its private key, with which the warm-up
//! reads private repositories through a `contents: read` token held in
//! memory; without them it warms public repositories only),
//! `GRIDOPS_AGENT_PACKAGE_CACHE` (`on` shares an npm and Cargo
//! cache between this machine's GitHub runner containers) and
//! `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB` (the size above which it is emptied;
//! default 30), `GRIDOPS_AGENT_RUNNER_CACHE` (`on` caches action archives and
//! tool versions for this machine's GitHub runner containers, verified by
//! hash) and `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` (its size limit; default 10),
//! `GRIDOPS_AGENT_PLAYWRIGHT_CACHE` (`on` caches the Playwright browsers this
//! machine's GitHub runner containers install, verified by hash) and
//! `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` (its size limit; default 10),
//! `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH` (`on`, with the Playwright cache on,
//! installs the browsers of each new Playwright release into that cache
//! before a job downloads them), and `GRIDOPS_AGENT_WORK_IN_MEMORY`
//! (`<pool>=<cap MiB>[,<pool>=<cap MiB>…]`: keeps the work folders of those
//! pools' GitHub runners that share the Docker socket in memory).

use std::{
    env,
    io::{BufRead as _, IsTerminal as _, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    str::FromStr,
    time::Duration,
};

use anyhow::{Context as _, Result};
#[cfg(unix)]
use gridops_host_agent::helper::SocketHelper;
use gridops_host_agent::{
    client::Client,
    container_job::{self, ContainerJob},
    dispatch::Trust,
    docker::{DockerRuntime, WORK_IN_MEMORY_SETTING},
    git_cache,
    journal::Journal,
    logs::LogBuffer,
    native::NativeRuntime,
    package_cache::{self, PackageCache},
    playwright_cache::{self, PlaywrightCache, Prefetch},
    runner_cache::{self, RunnerCache},
    runtime::HostRuntime,
    supervisor::{Stop, Supervisor},
};
use serde::{Deserialize, Serialize};

#[tokio::main]
async fn main() -> ExitCode {
    use tracing_subscriber::{layer::SubscriberExt as _, util::SubscriberInitExt as _};
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                // A service writes to a log file, where colour codes are noise.
                .with_ansi(std::io::stderr().is_terminal()),
        )
        .with(LOGS.layer())
        .init();
    match run().await {
        Ok(code) => code,
        Err(error) => {
            tracing::error!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

/// The agent's log lines, shipped to `GridOps` while connected.
static LOGS: std::sync::LazyLock<LogBuffer> = std::sync::LazyLock::new(LogBuffer::default);

/// Settings saved next to the journal at enrollment.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    fleet_url: Option<String>,
}

async fn run() -> Result<ExitCode> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let flags: Vec<String> = args.collect();
    match command.as_str() {
        "probe" => {
            use gridops_host_agent::helper::RuntimeHelper as _;
            let report = serde_json::json!({
                "os": gridops_host_agent::probe::host_os(),
                "architecture": gridops_host_agent::probe::architecture(),
                "measurement": format!("{:?}", gridops_host_agent::probe::measure()),
                "backends": host_runtime()?.backends().await,
                "docker_problem": docker_runtime().problem().await,
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(ExitCode::SUCCESS)
        }
        "helper" => {
            helper(
                flags
                    .first()
                    .cloned()
                    .context("usage: gridops-host-agent helper <socket>")?,
            )
            .await
        }
        "enroll" => {
            let journal = journal().await?;
            enroll(&journal, flags.iter().any(|flag| flag == "--replace")).await?;
            let start = !flags.iter().any(|flag| flag == "--no-start");
            if start && interactive() && confirm("Start the agent now?")? {
                return serve(journal).await;
            }
            Ok(ExitCode::SUCCESS)
        }
        "run" => serve(journal().await?).await,
        "version" | "--version" | "-V" => {
            println!(
                "gridops-host-agent {}",
                gridops_core::build_info::describe()
            );
            Ok(ExitCode::SUCCESS)
        }
        "" if interactive() => {
            let journal = journal().await?;
            if journal.identity().await?.is_none() {
                enroll(&journal, false).await?;
            }
            serve(journal).await
        }
        "" | "help" | "--help" | "-h" => {
            println!(
                "Usage: gridops-host-agent [enroll [--replace] [--no-start] | run | probe | version | helper <socket>]\n\n\
                 Run it with no arguments in a terminal to enroll this machine and start it."
            );
            Ok(ExitCode::SUCCESS)
        }
        other => anyhow::bail!("unknown command {other:?}; try `gridops-host-agent help`"),
    }
}

/// Enrolls with a code from the environment or a prompt, and saves the
/// `GridOps` address for later runs.
async fn enroll(journal: &Journal, replace: bool) -> Result<()> {
    let saved = load_saved()?;
    let url = match env::var("GRIDOPS_FLEET_URL").ok().or(saved.fleet_url) {
        Some(url) if !replace || !interactive() => url,
        current => prompt("GridOps address", current.as_deref())?,
    };
    let url = url.trim().trim_end_matches('/').to_owned();
    let client = Client::new(&url)?;
    let code = match env::var("GRIDOPS_ENROLLMENT_CODE") {
        Ok(code) => code,
        Err(_) if interactive() => prompt(
            if replace {
                "Recovery code"
            } else {
                "Enrollment code (from Machines → Add machine)"
            },
            None,
        )?,
        Err(_) => std::io::stdin()
            .lock()
            .lines()
            .next()
            .context("no enrollment code on stdin")??,
    };
    let supervisor = Supervisor::new(client, journal.clone(), name());
    if replace {
        supervisor.enroll_replacing(code.trim(), None).await?;
    } else {
        supervisor.enroll(code.trim(), None).await?;
    }
    save(&Saved {
        fleet_url: Some(url),
    })?;
    println!(
        "Enrolled as {}. Approve it in GridOps under Machines.",
        name()
    );
    Ok(())
}

async fn serve(journal: Journal) -> Result<ExitCode> {
    let url = env::var("GRIDOPS_FLEET_URL")
        .ok()
        .or(load_saved()?.fleet_url)
        .context("this machine isn't enrolled yet; run `gridops-host-agent enroll`")?;
    let supervisor = Supervisor::new(Client::new(&url)?, journal, name()).with_logs(LOGS.clone());
    let trust = Trust {
        docker_socket: env::var("GRIDOPS_AGENT_DOCKER_SOCKET").is_ok(),
    };
    tracing::info!(
        "gridops-host-agent {} connecting to {url}",
        gridops_core::build_info::describe()
    );
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let package_cache = package_cache()?;
    let runner_cache = start_go_prefetch(runner_cache());
    let playwright_cache = playwright_cache();
    start_playwright_prefetch(playwright_cache.as_ref());
    let stop = match env::var("GRIDOPS_AGENT_HELPER_SOCKET") {
        #[cfg(unix)]
        Ok(socket) => {
            if env::var_os("GRIDOPS_AGENT_GIT_CACHE_LISTEN").is_some() {
                tracing::warn!(
                    "GRIDOPS_AGENT_GIT_CACHE_LISTEN is ignored with GRIDOPS_AGENT_HELPER_SOCKET: the Git cache runs only beside an in-process runtime"
                );
            }
            publish_to_container_jobs(None, None);
            supervisor
                .with_runtime(SocketHelper::new(socket.into()), trust)
                .run(shutdown)
                .await?
        }
        _ => {
            let mut docker = with_work_in_memory(docker_runtime()).await;
            let git_cache = start_git_cache().await;
            publish_to_container_jobs(package_cache.as_ref(), git_cache.as_ref());
            if let Some(cache) = package_cache {
                docker = docker.with_package_cache(cache);
            }
            if let Some(cache) = git_cache {
                docker = docker.with_git_cache(cache);
            }
            if let Some(cache) = runner_cache {
                docker = docker.with_runner_cache(cache);
            }
            if let Some(cache) = playwright_cache {
                docker = docker.with_playwright_cache(cache);
            }
            supervisor
                .with_runtime(host_runtime_with(docker)?, trust)
                .run(shutdown)
                .await?
        }
    };
    Ok(match stop {
        Stop::Shutdown => ExitCode::SUCCESS,
        Stop::Incompatible => {
            tracing::error!("the server doesn't support this agent version; upgrade the agent");
            ExitCode::from(3)
        }
        Stop::CredentialRejected => {
            tracing::error!(
                "the server rejected this machine's credential; recover it in GridOps and run `gridops-host-agent enroll --replace`"
            );
            ExitCode::from(4)
        }
    })
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn prompt(label: &str, default: Option<&str>) -> Result<String> {
    loop {
        match default {
            Some(default) => print!("{label} [{default}]: "),
            None => print!("{label}: "),
        }
        std::io::stdout().flush()?;
        let mut line = String::new();
        if std::io::stdin().lock().read_line(&mut line)? == 0 {
            anyhow::bail!("no input");
        }
        let value = line.trim();
        if !value.is_empty() {
            return Ok(value.to_owned());
        }
        if let Some(default) = default {
            return Ok(default.to_owned());
        }
    }
}

fn confirm(question: &str) -> Result<bool> {
    let answer = prompt(&format!("{question} [Y/n]"), Some("y"))?;
    Ok(!answer.to_ascii_lowercase().starts_with('n'))
}

async fn journal() -> Result<Journal> {
    Journal::open(&state_dir()?.join("journal.sqlite")).await
}

fn saved_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("agent.json"))
}

fn load_saved() -> Result<Saved> {
    let path = saved_path()?;
    if !path.exists() {
        return Ok(Saved::default());
    }
    serde_json::from_slice(&std::fs::read(&path)?)
        .with_context(|| format!("reading {}", path.display()))
}

fn save(saved: &Saved) -> Result<()> {
    let path = saved_path()?;
    write_private(&path, &serde_json::to_vec_pretty(saved)?)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(unix)]
async fn helper(socket: String) -> Result<ExitCode> {
    use std::{os::unix::fs::PermissionsExt as _, sync::Arc};
    let runtime = host_runtime_with(with_work_in_memory(docker_runtime()).await)?;
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    gridops_host_agent::helper::serve(listener, Arc::new(runtime)).await?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(unix))]
async fn helper(_socket: String) -> Result<ExitCode> {
    anyhow::bail!("the runtime helper socket isn't available on this platform yet")
}

fn host_runtime() -> Result<HostRuntime> {
    host_runtime_with(docker_runtime())
}

/// [`host_runtime`] with the caller's Docker runtime.
fn host_runtime_with(docker: DockerRuntime) -> Result<HostRuntime> {
    Ok(HostRuntime::new(
        docker,
        NativeRuntime::new(state_dir()?.join("native")),
    ))
}

/// The Git cache when `GRIDOPS_AGENT_GIT_CACHE_LISTEN` is set (#297). It runs
/// only in `run`'s own process, beside the runtime it serves: with a separate
/// helper (`GRIDOPS_AGENT_HELPER_SOCKET`) the runtime can't see it. A cache
/// that can't start (a malformed or unspecified address, its root or CA) is
/// logged and the agent runs without it; one that can't bind yet keeps
/// trying in the background.
async fn start_git_cache() -> Option<git_cache::Handle> {
    let listen = env::var("GRIDOPS_AGENT_GIT_CACHE_LISTEN").ok()?;
    let Ok(listen) = listen.trim().parse::<std::net::SocketAddr>() else {
        tracing::error!(
            "GRIDOPS_AGENT_GIT_CACHE_LISTEN={listen:?} is not an address and port (such as 172.17.0.1:7878); running without the Git cache"
        );
        return None;
    };
    let max_bytes =
        env::var("GRIDOPS_AGENT_GIT_CACHE_MAX_GB").map_or(git_cache::DEFAULT_MAX_BYTES, |value| {
            let bytes = value
                .trim()
                .parse::<u64>()
                .ok()
                .and_then(|gb| gb.checked_mul(git_cache::GIB));
            bytes.unwrap_or_else(|| {
                tracing::warn!(
                    "GRIDOPS_AGENT_GIT_CACHE_MAX_GB={value:?} is not a number of GB; using {} GB",
                    git_cache::DEFAULT_MAX_BYTES / git_cache::GIB
                );
                git_cache::DEFAULT_MAX_BYTES
            })
        });
    let root = match state_dir() {
        Ok(state) => state.join("git-cache"),
        Err(error) => {
            tracing::error!("running without the Git cache: {error:#}");
            return None;
        }
    };
    let seconds = |name: &str, default| {
        git_cache::seconds_setting(name, env::var(name).ok().as_deref(), default)
    };
    let check_memory = "GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB";
    let mut config = git_cache::Config::new(root, listen)
        .with_max_bytes(max_bytes)
        .with_check_memory(git_cache::memory_setting(
            check_memory,
            env::var(check_memory).ok().as_deref(),
        ))
        .with_request_refresh_limit(seconds(
            "GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS",
            git_cache::DEFAULT_REQUEST_REFRESH_LIMIT,
        ))
        .with_warm_interval(seconds(
            "GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS",
            git_cache::DEFAULT_WARM_INTERVAL,
        ))
        .with_warm_window(seconds(
            "GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS",
            git_cache::DEFAULT_WARM_WINDOW,
        ));
    let setting = |name: &str| env::var(name).ok();
    if let Some(app) = git_cache::app_settings(
        setting("GRIDOPS_AGENT_GIT_CACHE_APP_ID").as_deref(),
        setting("GRIDOPS_AGENT_GIT_CACHE_APP_INSTALLATION_ID").as_deref(),
        setting("GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE").as_deref(),
    ) {
        config = config.with_app(app);
    }
    match git_cache::start(config).await {
        Ok(cache) => Some(cache),
        Err(error) => {
            tracing::error!("running without the Git cache: {error:#}");
            None
        }
    }
}

/// Prepares `<state dir>/container-job` (#391) and publishes in it the caches that are on, for
/// `container:` jobs that opt in: the package cache's variables and the Git cache's
/// configuration, address and CA certificate. A cache that is off has no files there, so a job
/// never sees a cache the machine no longer has. A failure is logged: runner containers do not
/// depend on the folder.
fn publish_to_container_jobs(
    package_cache: Option<&PackageCache>,
    git_cache: Option<&git_cache::Handle>,
) {
    let jobs = match state_dir() {
        Ok(state) => ContainerJob::new(&state),
        Err(error) => {
            tracing::warn!("container jobs get no host caches: {error:#}");
            return;
        }
    };
    if let Err(error) = jobs.prepare() {
        tracing::warn!(
            "container jobs get no host caches: could not prepare {}: {error}",
            jobs.root().display()
        );
        return;
    }
    if let Some(cache) = package_cache
        && let Err(error) = jobs.publish_package_cache(&cache.job_env())
    {
        tracing::warn!(
            "container jobs get no package cache: could not write to {}: {error}",
            jobs.root().display()
        );
    }
    if let Some(cache) = git_cache {
        let ca = format!("{}/{}", container_job::MOUNT_POINT, container_job::CA);
        if let Err(error) =
            jobs.publish_git_cache(cache.ca_file(), cache.listen_addr(), &cache.job_env(&ca))
        {
            tracing::warn!(
                "container jobs get no Git cache: could not write to {}: {error}",
                jobs.root().display()
            );
        }
    }
}

fn docker_runtime() -> DockerRuntime {
    DockerRuntime::new(
        env::var("GRIDOPS_AGENT_DOCKER_NETWORK").ok(),
        env::var("GRIDOPS_AGENT_DOCKER_SOCKET").ok(),
    )
}

/// `docker` with the pools of `GRIDOPS_AGENT_WORK_IN_MEMORY` (#414), once the
/// work folders in memory a crash left are gone. They are looked for without
/// the setting too: it may have been removed since. The process that runs the
/// runtime reads it: `run`, or the separate helper.
async fn with_work_in_memory(docker: DockerRuntime) -> DockerRuntime {
    let docker = match env::var(WORK_IN_MEMORY_SETTING) {
        Ok(setting) => docker.with_work_in_memory(&setting),
        Err(_) => docker,
    };
    docker.sweep_work_in_memory().await;
    docker
}

/// The host package cache (#298) for `serve`'s in-process runtime, when
/// `GRIDOPS_AGENT_PACKAGE_CACHE=on`, with its hourly check started. With a
/// separate helper (`GRIDOPS_AGENT_HELPER_SOCKET`) it stays off: the runtime
/// is in another process. Its folders are prepared here too, but a failure
/// only warns: each runner's start prepares them again and refuses without
/// them.
fn package_cache() -> Result<Option<PackageCache>> {
    if !package_cache::enabled(env::var("GRIDOPS_AGENT_PACKAGE_CACHE").ok().as_deref()) {
        return Ok(None);
    }
    if cfg!(unix) && env::var("GRIDOPS_AGENT_HELPER_SOCKET").is_ok() {
        tracing::warn!(
            "GRIDOPS_AGENT_PACKAGE_CACHE is on, but the package cache works only without GRIDOPS_AGENT_HELPER_SOCKET, so it stays off"
        );
        return Ok(None);
    }
    let max_gb: u64 = env_value(
        "GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB",
        package_cache::DEFAULT_MAX_GB,
    )?;
    let cache = PackageCache::new(
        state_dir()?,
        max_gb.saturating_mul(package_cache::BYTES_PER_GB),
    );
    if let Err(error) = cache.prepare() {
        tracing::warn!(
            "Could not prepare the package cache {}: {error}; runners that need it will not start until it can be",
            cache.root().display()
        );
    }
    tracing::info!(
        "Package cache on at {}, emptied above {max_gb} GB when no runner runs",
        cache.root().display()
    );
    tokio::spawn(check_package_cache_hourly(cache.clone()));
    Ok(Some(cache))
}

/// Checks the package cache every hour, for as long as the agent runs, and
/// when the check did not empty it, runs its integrity pass (#300). A failed
/// check or pass is logged and tried again the next hour.
async fn check_package_cache_hourly(cache: PackageCache) {
    let mut hourly = tokio::time::interval(Duration::from_hours(1));
    hourly.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is immediate; the first check is an hour after the start.
    hourly.tick().await;
    loop {
        hourly.tick().await;
        match gridops_host_agent::docker::check_package_cache(&cache).await {
            Ok(false) => {
                if let Err(error) = gridops_host_agent::docker::verify_package_cache(&cache).await {
                    tracing::warn!(
                        "Could not verify the package cache {}: {error:#}",
                        cache.root().display()
                    );
                }
            }
            Ok(true) => {}
            Err(error) => {
                tracing::warn!(
                    "Could not check the package cache {}: {error:#}",
                    cache.root().display()
                );
            }
        }
    }
}

/// The verified runner cache (#299) for `serve`'s in-process runtime, when
/// `GRIDOPS_AGENT_RUNNER_CACHE=on`, with its hourly pass started. With a
/// separate helper (`GRIDOPS_AGENT_HELPER_SOCKET`) it stays off: the runtime
/// is in another process. A `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` that is not a
/// number of GB is logged and the default used, as for the Git cache; a state
/// directory that cannot be found leaves the cache off. Nothing here stops the
/// agent.
fn runner_cache() -> Option<RunnerCache> {
    if !runner_cache::enabled(env::var("GRIDOPS_AGENT_RUNNER_CACHE").ok().as_deref()) {
        return None;
    }
    if cfg!(unix) && env::var("GRIDOPS_AGENT_HELPER_SOCKET").is_ok() {
        tracing::warn!(
            "GRIDOPS_AGENT_RUNNER_CACHE is on, but the runner cache works only without GRIDOPS_AGENT_HELPER_SOCKET, so it stays off"
        );
        return None;
    }
    let max_gb = max_gb(
        "GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB",
        runner_cache::DEFAULT_MAX_GB,
    );
    let state = match state_dir() {
        Ok(state) => state,
        Err(error) => {
            tracing::error!("running without the runner cache: {error:#}");
            return None;
        }
    };
    let cache = RunnerCache::new(state, max_gb.saturating_mul(runner_cache::BYTES_PER_GB));
    tracing::info!(
        "Runner cache on at {}, verified hourly and pruned above {max_gb} GB",
        cache.root().display()
    );
    tokio::spawn(check_runner_cache_hourly(cache.clone()));
    Some(cache)
}

/// Runs the runner cache's pass every hour, for as long as the agent runs. A
/// failed pass is logged and tried again the next hour.
async fn check_runner_cache_hourly(cache: RunnerCache) {
    // A store of the layout before #365 becomes units now, not at the first pass an hour from
    // now: until then no Start could mount its tools. One entry is converted at a time under the
    // exclusive lock, so a Start meanwhile mounts the units converted so far.
    cache.convert_old_store().await;
    let mut hourly = tokio::time::interval(Duration::from_hours(1));
    hourly.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is immediate; the first pass is an hour after the start.
    hourly.tick().await;
    loop {
        hourly.tick().await;
        if let Err(error) = gridops_host_agent::docker::check_runner_cache(&cache).await {
            tracing::warn!(
                "Could not finish the runner cache pass over {}: {error:#}",
                cache.root().display()
            );
        }
    }
}

/// The Playwright browser cache (#304) for `serve`'s in-process runtime, when
/// `GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on`, with its own hourly pass started (it
/// can be on without the runner cache). With a separate helper
/// (`GRIDOPS_AGENT_HELPER_SOCKET`) it stays off: the runtime is in another
/// process. A `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` that is not a number of
/// GB is logged and the default used; a state directory that cannot be found
/// leaves the cache off. Nothing here stops the agent.
fn playwright_cache() -> Option<PlaywrightCache> {
    if !playwright_cache::enabled(env::var("GRIDOPS_AGENT_PLAYWRIGHT_CACHE").ok().as_deref()) {
        return None;
    }
    if cfg!(unix) && env::var("GRIDOPS_AGENT_HELPER_SOCKET").is_ok() {
        tracing::warn!(
            "GRIDOPS_AGENT_PLAYWRIGHT_CACHE is on, but the Playwright cache works only without GRIDOPS_AGENT_HELPER_SOCKET, so it stays off"
        );
        return None;
    }
    let max_gb = max_gb(
        "GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB",
        playwright_cache::DEFAULT_MAX_GB,
    );
    let state = match state_dir() {
        Ok(state) => state,
        Err(error) => {
            tracing::error!("running without the Playwright cache: {error:#}");
            return None;
        }
    };
    let cache = PlaywrightCache::new(state, max_gb.saturating_mul(runner_cache::BYTES_PER_GB));
    tracing::info!(
        "Playwright cache on at {}, verified hourly and pruned above {max_gb} GB",
        cache.root().display()
    );
    tokio::spawn(check_playwright_cache_hourly(cache.clone()));
    Some(cache)
}

/// Runs the Playwright cache's pass every hour, for as long as the agent runs.
/// A failed pass is logged and tried again the next hour.
async fn check_playwright_cache_hourly(cache: PlaywrightCache) {
    let mut hourly = tokio::time::interval(Duration::from_hours(1));
    hourly.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is immediate; the first pass is an hour after the start.
    hourly.tick().await;
    loop {
        hourly.tick().await;
        if let Err(error) = gridops_host_agent::docker::check_playwright_cache(&cache).await {
            tracing::warn!(
                "Could not finish the Playwright cache pass over {}: {error:#}",
                cache.root().display()
            );
        }
    }
}

/// The runner cache's Go prefetch (#378), when `GRIDOPS_AGENT_GO_PREFETCH=on`:
/// the cache is turned to record the Go versions jobs ask for at Cleanup, and
/// a round every [`runner_cache::go::ROUND_INTERVAL`], the first at once,
/// fetches them into the store. Answers the cache for the runtime. It needs
/// the runner cache: with the cache off it is logged and stays off.
fn start_go_prefetch(cache: Option<RunnerCache>) -> Option<RunnerCache> {
    if !runner_cache::go::prefetch_enabled(env::var("GRIDOPS_AGENT_GO_PREFETCH").ok().as_deref()) {
        return cache;
    }
    let Some(cache) = cache else {
        tracing::warn!(
            "GRIDOPS_AGENT_GO_PREFETCH is on, but the prefetch needs the runner cache (GRIDOPS_AGENT_RUNNER_CACHE=on, without GRIDOPS_AGENT_HELPER_SOCKET), so it stays off"
        );
        return None;
    };
    let cache = cache.with_go_prefetch(true);
    tracing::info!(
        "Runner cache: Go prefetch on: the Go versions jobs' go.mod files and workflows ask for are fetched into the store"
    );
    let prefetch = runner_cache::go::GoPrefetch::new(cache.clone());
    tokio::spawn(async move {
        let mut rounds = tokio::time::interval(runner_cache::go::ROUND_INTERVAL);
        rounds.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            rounds.tick().await;
            if let Err(error) = prefetch.round().await {
                tracing::warn!("Runner cache: Go prefetch round failed: {error:#}");
            }
        }
    });
    Some(cache)
}

/// The Playwright cache's prefetch (#335), when
/// `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on`: its loop is started on `cache`, the
/// runtime's (so it shares the image the runtime's Prepares and Starts
/// remember). It needs the Playwright cache: with the cache off, including off
/// because of `GRIDOPS_AGENT_HELPER_SOCKET`, it is logged and stays off.
fn start_playwright_prefetch(cache: Option<&PlaywrightCache>) {
    if !playwright_cache::prefetch_enabled(
        env::var("GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH")
            .ok()
            .as_deref(),
    ) {
        return;
    }
    let Some(cache) = cache else {
        tracing::warn!(
            "GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH is on, but the prefetch needs the Playwright cache (GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on, without GRIDOPS_AGENT_HELPER_SOCKET), so it stays off"
        );
        return;
    };
    tracing::info!(
        "Playwright cache: prefetch on: the latest Playwright release is checked once a GitHub runner's image is known, then daily, and when a runner downloads a browser the cache lacks"
    );
    tokio::spawn(prefetch_playwright_browsers(Prefetch::new(cache.clone())));
}

/// Runs a round of the prefetch every [`playwright_cache::SIGHTING_INTERVAL`],
/// the first at once, for as long as the agent runs. The round decides
/// whether a check is due and logs its own failures.
async fn prefetch_playwright_browsers(prefetch: Prefetch) {
    let mut rounds = tokio::time::interval(playwright_cache::SIGHTING_INTERVAL);
    rounds.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        rounds.tick().await;
        gridops_host_agent::docker::prefetch_playwright_browsers(&prefetch).await;
    }
}

/// A cache's size limit in GB from the setting `name`, or `default` when it is
/// unset. A value that is not a number of GB (or too large to count in bytes)
/// is logged and `default` used: it never stops the agent. The runner cache and
/// the Playwright cache share it.
fn max_gb(name: &str, default: u64) -> u64 {
    env::var(name).map_or(default, |value| {
        value
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|gb| gb.checked_mul(runner_cache::BYTES_PER_GB).is_some())
            .unwrap_or_else(|| {
                tracing::warn!("{name}={value:?} is not a number of GB; using {default} GB");
                default
            })
    })
}

/// The setting `name` parsed, or `default` when it is unset or blank. A value
/// that does not parse is an error naming the setting.
fn env_value<T>(name: &str, default: T) -> Result<T>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map_or(Ok(default), |value| {
            value
                .trim()
                .parse()
                .with_context(|| format!("{name} is invalid"))
        })
}

/// `GRIDOPS_AGENT_STATE_DIR`, else `.gridops/host-agent` in the user's home,
/// so enrolling never needs administrator rights.
fn state_dir() -> Result<PathBuf> {
    if let Ok(dir) = env::var("GRIDOPS_AGENT_STATE_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let home = env::var("HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .context("set GRIDOPS_AGENT_STATE_DIR; no home directory found")?;
    Ok(PathBuf::from(home).join(".gridops").join("host-agent"))
}

fn name() -> String {
    env::var("GRIDOPS_AGENT_NAME").ok().unwrap_or_else(|| {
        std::process::Command::new("hostname")
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "gridops-host".to_owned())
    })
}
