//! What a `container:` job can opt into (#391). The runner creates a container job's container
//! itself, so none of the variables or mounts the agent gives a runner container reach its steps.
//! A workflow opts in instead: it mounts `<state dir>/package-cache` read-write at
//! `/gridops-cache` and this folder, `<state dir>/container-job`, read-only at
//! [`MOUNT_POINT`], and runs [`SCRIPT`] in a step before `actions/checkout`, appending what it
//! prints to `$GITHUB_ENV`.
//!
//! The folder holds, all written by the agent:
//! - [`SCRIPT`], always. It prints `GRIDOPS_HOST_CACHE=off` when the machine has no package
//!   cache, so the step is also the workflow's detect step for its cache gate.
//! - [`CACHE_ENV`], while the package cache is on: the variables a runner container gets
//!   ([`crate::package_cache::PackageCache::job_env`]).
//! - [`GIT_ENV`], [`GIT_ADDRESS`] and [`CA`], while the Git cache is configured: git's
//!   configuration for the listener, the listener's address, and the CA certificate (the one
//!   file a runner container is also given). [`SCRIPT`] prints the git configuration only when
//!   the listener accepts a connection, so a stopped listener never fails a checkout.
//!
//! Jobs see the folder read-only, so no job can change what another job's step prints. The
//! agent creates it (mode 0755) at every start, so the daemon never makes it as root for a
//! job that mounts it, and removes the files of a cache that is off, so a job never sees a
//! cache the machine no longer has.

use std::{
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
};

/// The folder in the state directory.
pub const FOLDER: &str = "container-job";
/// Where a workflow mounts the folder.
pub const MOUNT_POINT: &str = "/gridops-host";
/// The script a workflow runs.
pub const SCRIPT: &str = "env.sh";
/// The package cache's variables, one `NAME=value` per line.
pub const CACHE_ENV: &str = "cache.env";
/// Git's configuration for the Git cache, one `NAME=value` per line.
pub const GIT_ENV: &str = "git-cache.env";
/// The Git cache listener's host and port, on one line, separated by a space.
pub const GIT_ADDRESS: &str = "git-cache.address";
/// The Git cache's CA certificate.
pub const CA: &str = "ca.pem";

/// [`SCRIPT`]'s content. It reads only the files beside it, prints only lines of the files the
/// agent wrote, and fails only when it cannot read its own folder: the workflow's step then
/// writes `GRIDOPS_HOST_CACHE=off` itself.
pub const SCRIPT_CONTENT: &str = r#"#!/usr/bin/env bash
# Written by gridops-host-agent (#391). Prints the variables a container job gets from the
# machine's host caches, one NAME=value per line, for "$GITHUB_ENV".
set -u
here=${BASH_SOURCE[0]%/*}
if [ -f "$here/cache.env" ]; then
  cat "$here/cache.env" || exit 1
else
  echo "GRIDOPS_HOST_CACHE=off"
fi
if [ -f "$here/git-cache.env" ] && [ -f "$here/git-cache.address" ] && [ -f "$here/ca.pem" ]; then
  read -r host port < "$here/git-cache.address" || exit 0
  if timeout 3 bash -c 'exec 3<>"/dev/tcp/$1/$2"' _ "$host" "$port" 2>/dev/null; then
    cat "$here/git-cache.env" || exit 1
  fi
fi
"#;

/// The folder of one agent.
#[derive(Clone, Debug)]
pub struct ContainerJob {
    root: PathBuf,
}

impl ContainerJob {
    /// The folder at `<state_dir>/container-job`. Nothing is created until [`Self::prepare`].
    pub fn new(state_dir: &Path) -> Self {
        Self {
            root: state_dir.join(FOLDER),
        }
    }

    /// `<state dir>/container-job`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Creates the folder (mode 0755) when it is missing, writes [`SCRIPT`], and removes the
    /// files of both caches: the agent publishes again what is on. A folder the agent cannot
    /// write (one the daemon made as root for a job that mounted it before this agent ran) is
    /// removed when it is empty, as such a folder is, and otherwise moved aside to
    /// `package-cache.emptying-<id>`, where the package cache's hourly check deletes it with what
    /// is in it (by hand with the package cache off), then made again. The state directory itself
    /// is never created.
    pub fn prepare(&self) -> io::Result<()> {
        if let Err(error) = self.make() {
            if error.kind() != io::ErrorKind::PermissionDenied {
                return Err(error);
            }
            if fs::remove_dir(&self.root).is_ok() {
                tracing::warn!(
                    "{} could not be written (made by another user), so it was removed and made again",
                    self.root.display()
                );
            } else {
                let aside = self.root.with_file_name(format!(
                    "{}{}",
                    crate::package_cache::EMPTYING_PREFIX,
                    uuid::Uuid::new_v4().simple()
                ));
                fs::rename(&self.root, &aside)?;
                tracing::warn!(
                    "{} could not be written (made by another user), so it was moved aside to {} and made again",
                    self.root.display(),
                    aside.display()
                );
            }
            self.make()?;
        }
        Ok(())
    }

    fn make(&self) -> io::Result<()> {
        crate::package_cache::create_folder(&self.root)?;
        for name in [CACHE_ENV, GIT_ENV, GIT_ADDRESS, CA] {
            remove(&self.root.join(name))?;
        }
        write(&self.root.join(SCRIPT), SCRIPT_CONTENT.as_bytes(), 0o755)
    }

    /// Publishes the package cache: [`CACHE_ENV`] with `variables`.
    pub fn publish_package_cache(&self, variables: &[(String, String)]) -> io::Result<()> {
        write(&self.root.join(CACHE_ENV), &env_lines(variables)?, 0o644)
    }

    /// Publishes the Git cache: the CA certificate from `ca_file`, the listener's `address`, and
    /// `variables`, git's configuration (written last, so the script never finds it without the
    /// other two).
    pub fn publish_git_cache(
        &self,
        ca_file: &Path,
        address: SocketAddr,
        variables: &[(String, String)],
    ) -> io::Result<()> {
        write(&self.root.join(CA), &fs::read(ca_file)?, 0o644)?;
        write(
            &self.root.join(GIT_ADDRESS),
            format!("{} {}\n", address.ip(), address.port()).as_bytes(),
            0o644,
        )?;
        write(&self.root.join(GIT_ENV), &env_lines(variables)?, 0o644)
    }
}

/// `NAME=value` lines for `$GITHUB_ENV`. A name or value with a line break could add a variable
/// of its own, so it is refused.
fn env_lines(variables: &[(String, String)]) -> io::Result<Vec<u8>> {
    let mut lines = String::new();
    for (name, value) in variables {
        if name.is_empty() || [name, value].iter().any(|part| part.contains(['\n', '\r'])) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "a variable for {CACHE_ENV} or {GIT_ENV} has a line break or no name: {name:?}"
                ),
            ));
        }
        lines.push_str(name);
        lines.push('=');
        lines.push_str(value);
        lines.push('\n');
    }
    Ok(lines.into_bytes())
}

/// Writes `bytes` to `path` with `mode`, through a temporary file beside it and a rename, so a job
/// reading it at the same time sees either the old file or the new one.
fn write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        fs::write(&temporary, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Removes the file at `path`; one that is already gone is no error.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
