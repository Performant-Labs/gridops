//! What a `container:` job can opt into (#391): the folder the agent publishes in, and the script
//! a workflow runs from it, run here with bash as a job's step runs it.

use std::{
    fs,
    net::{SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use gridops_host_agent::container_job::{
    CA, CACHE_ENV, ContainerJob, FOLDER, GIT_ADDRESS, GIT_ENV, SCRIPT,
};

fn scratch() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("container-job-")
        .tempdir()?)
}

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::metadata(path)?.permissions().mode() & 0o7777)
}

fn variables(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// What the workflow's step appends to `$GITHUB_ENV`: `bash <folder>/env.sh`, or
/// `GRIDOPS_HOST_CACHE=off` when that fails. Answers the lines and how long the script took.
fn step(folder: &Path) -> Result<(Vec<String>, Duration)> {
    let started = Instant::now();
    let output = Command::new("bash")
        .arg(folder.join(SCRIPT))
        .output()
        .context("bash")?;
    let took = started.elapsed();
    let text = if output.status.success() {
        String::from_utf8(output.stdout)?
    } else {
        "GRIDOPS_HOST_CACHE=off\n".to_owned()
    };
    Ok((text.lines().map(str::to_owned).collect(), took))
}

fn ca_file(scratch: &Path) -> Result<std::path::PathBuf> {
    let ca = scratch.join("agent-ca.pem");
    fs::write(
        &ca,
        "-----BEGIN CERTIFICATE-----\nstand-in\n-----END CERTIFICATE-----\n",
    )?;
    Ok(ca)
}

/// With no cache published, the step writes only `GRIDOPS_HOST_CACHE=off`, so it is the
/// workflow's detect step too. A machine with no folder at all (a GitHub-hosted runner, where the
/// mount is an empty folder) gives the same.
#[test]
fn with_no_cache_published_the_step_turns_the_gate_off() -> Result<()> {
    let scratch = scratch()?;
    let jobs = ContainerJob::new(scratch.path());
    jobs.prepare()?;
    let folder = scratch.path().join(FOLDER);
    ensure!(mode(&folder)? == 0o755, "the folder is 0755");
    ensure!(mode(&folder.join(SCRIPT))? == 0o755, "the script is 0755");
    let (lines, _) = step(&folder)?;
    ensure!(lines == ["GRIDOPS_HOST_CACHE=off"], "{lines:?}");

    let empty = scratch.path().join("empty-mount");
    fs::create_dir(&empty)?;
    let (lines, _) = step(&empty)?;
    ensure!(lines == ["GRIDOPS_HOST_CACHE=off"], "{lines:?}");
    Ok(())
}

/// The package cache's variables are printed as published, and the Git cache's configuration
/// only while its listener accepts a connection: a stopped listener never fails a checkout, and
/// the step does not wait for it.
#[test]
fn the_step_prints_the_published_caches_and_git_only_while_the_listener_answers() -> Result<()> {
    let scratch = scratch()?;
    let jobs = ContainerJob::new(scratch.path());
    jobs.prepare()?;
    let folder = scratch.path().join(FOLDER);
    jobs.publish_package_cache(&variables(&[
        ("npm_config_cache", "/gridops-cache/npm"),
        ("GRIDOPS_HOST_CACHE", "on"),
    ]))?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let git = variables(&[
        ("GIT_CONFIG_COUNT", "2"),
        ("GIT_CONFIG_KEY_0", "http.https://github.com/.proxy"),
        ("GIT_CONFIG_VALUE_0", &format!("http://{address}")),
        ("GIT_CONFIG_KEY_1", "http.https://github.com/.sslCAInfo"),
        ("GIT_CONFIG_VALUE_1", "/gridops-host/ca.pem"),
    ]);
    jobs.publish_git_cache(&ca_file(scratch.path())?, address, &git)?;
    ensure!(
        fs::read(folder.join(CA))? == fs::read(ca_file(scratch.path())?)?,
        "the CA certificate is copied as it is"
    );
    for name in [CACHE_ENV, GIT_ENV, GIT_ADDRESS, CA] {
        ensure!(mode(&folder.join(name))? == 0o644, "{name} is 0644");
    }

    let (lines, _) = step(&folder)?;
    let mut expected = vec![
        "npm_config_cache=/gridops-cache/npm".to_owned(),
        "GRIDOPS_HOST_CACHE=on".to_owned(),
    ];
    expected.extend(git.iter().map(|(name, value)| format!("{name}={value}")));
    ensure!(lines == expected, "listener up: {lines:?}");

    drop(listener);
    let (lines, took) = step(&folder)?;
    ensure!(
        lines == expected[..2],
        "listener down: no git configuration: {lines:?}"
    );
    ensure!(
        took < Duration::from_secs(3),
        "a refused connection must not wait: {took:?}"
    );

    // An address that never answers (a black hole) is given up on after 3 s.
    let silent: SocketAddr = "192.0.2.1:7878".parse()?;
    jobs.publish_git_cache(&ca_file(scratch.path())?, silent, &git)?;
    let (lines, took) = step(&folder)?;
    ensure!(lines == expected[..2], "silent listener: {lines:?}");
    ensure!(
        took < Duration::from_secs(6),
        "an address that never answers is given up on: {took:?}"
    );
    Ok(())
}

/// Every start begins again from what is on: the files of a cache that is now off are removed,
/// and the script is written again.
#[test]
fn prepare_removes_what_a_cache_that_is_now_off_published() -> Result<()> {
    let scratch = scratch()?;
    let jobs = ContainerJob::new(scratch.path());
    jobs.prepare()?;
    jobs.publish_package_cache(&variables(&[("GRIDOPS_HOST_CACHE", "on")]))?;
    jobs.publish_git_cache(
        &ca_file(scratch.path())?,
        "127.0.0.1:1".parse()?,
        &variables(&[("GIT_CONFIG_COUNT", "0")]),
    )?;
    let folder = scratch.path().join(FOLDER);
    fs::write(folder.join(SCRIPT), "exit 1\n")?;
    jobs.prepare()?;
    for name in [CACHE_ENV, GIT_ENV, GIT_ADDRESS, CA] {
        ensure!(!folder.join(name).exists(), "{name} must be removed");
    }
    let (lines, _) = step(&folder)?;
    ensure!(lines == ["GRIDOPS_HOST_CACHE=off"], "{lines:?}");
    Ok(())
}

/// A value with a line break would add a variable of its own to `$GITHUB_ENV`, so it is refused
/// and nothing is written.
#[test]
fn a_variable_with_a_line_break_is_refused() -> Result<()> {
    let scratch = scratch()?;
    let jobs = ContainerJob::new(scratch.path());
    jobs.prepare()?;
    let refused = jobs.publish_package_cache(&variables(&[("A", "1\nB=2")]));
    ensure!(refused.is_err(), "a line break must be refused");
    ensure!(
        !scratch.path().join(FOLDER).join(CACHE_ENV).exists(),
        "nothing is written"
    );
    Ok(())
}

/// A folder the agent cannot write (the daemon made it as root for a job that mounted it before
/// the agent ran) is made again.
#[test]
fn an_unwritable_folder_is_made_again() -> Result<()> {
    if Command::new("id").arg("-u").output()?.stdout == b"0\n" {
        return Ok(());
    }
    let scratch = scratch()?;
    let folder = scratch.path().join(FOLDER);
    fs::create_dir(&folder)?;
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555))?;
    let jobs = ContainerJob::new(scratch.path());
    let prepared = jobs.prepare();
    // Restore write access to whatever is left, so the scratch folder can be removed.
    for entry in fs::read_dir(scratch.path())?.flatten() {
        let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o755));
    }
    prepared?;
    ensure!(mode(&folder)? == 0o755, "made again with mode 0755");
    ensure!(folder.join(SCRIPT).is_file(), "with its script");
    Ok(())
}

/// A folder the agent cannot write that is not empty is moved aside under the package cache's
/// emptying prefix, which the package cache's hourly check deletes, and made again.
#[test]
fn an_unwritable_folder_that_is_not_empty_is_moved_aside_for_the_sweep() -> Result<()> {
    if Command::new("id").arg("-u").output()?.stdout == b"0\n" {
        return Ok(());
    }
    let scratch = scratch()?;
    let folder = scratch.path().join(FOLDER);
    fs::create_dir(&folder)?;
    fs::write(folder.join("left-by-a-job"), "x")?;
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555))?;
    let prepared = ContainerJob::new(scratch.path()).prepare();
    let aside: Vec<_> = fs::read_dir(scratch.path())?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .starts_with("package-cache.emptying-")
            })
        })
        .collect();
    for path in &aside {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    prepared?;
    ensure!(aside.len() == 1, "moved aside for the sweep: {aside:?}");
    ensure!(
        aside[0].join("left-by-a-job").is_file(),
        "with what was in it"
    );
    ensure!(mode(&folder)? == 0o755, "made again with mode 0755");
    ensure!(folder.join(SCRIPT).is_file(), "with its script");
    Ok(())
}
