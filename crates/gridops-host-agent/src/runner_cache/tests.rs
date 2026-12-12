//! #365, Start's part of the runner cache for a runner that shares the Docker socket, on disk.
//!
//! Such a runner keeps its folders at fixed host paths (`gridops_core::fleet::SHARED_WORK_ROOT`)
//! that a test cannot write, so `tests/runner_cache.rs` checks its `docker create` arguments
//! through `RunnerCache::runner_args(_, true)` and this module checks what Start makes in a work
//! folder it is given ([`RunnerCache::start_args`] with `Some(work)`). That is the host's view of
//! `<work>/_tool`, the one a container job gets through the socket, where Docker's nested mounts do
//! not exist: only the mount points the agent made.

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use gridops_core::fleet::ids::PreparedEnvironmentId;

use super::RunnerCache;

/// The host's arch as Node's `os.arch()` names it: the only arch Start mounts.
const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};
/// Another arch a job's tool cache may hold: stored, never mounted.
const OTHER_ARCH: &str = if cfg!(target_arch = "aarch64") {
    "x64"
} else {
    "arm64"
};
/// Far above anything a test writes.
const PLENTY: u64 = 10 * 1024 * 1024 * 1024;

/// A temporary folder, removed when it is dropped: its path, and the guard that removes it.
struct Scratch(
    PathBuf,
    #[expect(dead_code, reason = "held only to remove the folder on drop")] tempfile::TempDir,
);

impl Scratch {
    fn new(tag: &str) -> Result<Self> {
        let folder = tempfile::Builder::new()
            .prefix(&format!("gridops-runner-cache-unit-{tag}-"))
            .tempdir()?;
        Ok(Self(folder.path().to_path_buf(), folder))
    }
}

/// Writes a finished `@actions/tool-cache` entry `<tool>/<version>/<arch>` with its
/// `<arch>.complete` marker under `tool_cache`.
fn write_tool(tool_cache: &Path, tool: &str, version: &str, arch: &str) -> Result<()> {
    let entry = tool_cache.join(tool).join(version).join(arch);
    fs::create_dir_all(entry.join("bin"))?;
    fs::write(entry.join("bin").join(tool), format!("{tool} {version}\n"))?;
    fs::set_permissions(
        entry.join("bin").join(tool),
        fs::Permissions::from_mode(0o755),
    )?;
    symlink(tool, entry.join("bin").join(format!("{tool}-alias")))?;
    fs::write(
        tool_cache
            .join(tool)
            .join(version)
            .join(format!("{arch}.complete")),
        "",
    )?;
    Ok(())
}

/// Every path under `root`, relative, with whether it is a folder; none when `root` is missing.
fn paths(root: &Path) -> Result<BTreeMap<String, bool>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            let is_folder = fs::symlink_metadata(&path)?.is_dir();
            if is_folder {
                pending.push(path.clone());
            }
            found.insert(
                path.strip_prefix(root)?.to_string_lossy().into_owned(),
                is_folder,
            );
        }
    }
    Ok(found)
}

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::symlink_metadata(path)
        .with_context(|| format!("{} is missing", path.display()))?
        .permissions()
        .mode()
        & 0o777)
}

/// The `(source, target, read-only)` of each `--mount` in `args`.
fn mounts(args: &[String]) -> Vec<(String, String, bool)> {
    args.windows(2)
        .filter(|pair| pair[0] == "--mount")
        .map(|pair| {
            let fields: Vec<(&str, &str)> = pair[1]
                .split(',')
                .map(|field| field.split_once('=').unwrap_or((field, "")))
                .collect();
            let field = |keys: &[&str]| {
                fields
                    .iter()
                    .find(|(key, _)| keys.contains(key))
                    .map(|(_, value)| (*value).to_owned())
                    .unwrap_or_default()
            };
            let read_only = fields
                .iter()
                .any(|(key, value)| (*key == "readonly" || *key == "ro") && *value != "false");
            (
                field(&["source", "src"]),
                field(&["target", "destination", "dst"]),
                read_only,
            )
        })
        .collect()
}

/// #365 req 2, req 3 (the marker rule), req 4 and A finding 5, a runner sharing the socket: with
/// `node 20.1.0` and `go 1.22.0` of the host's arch in the store (and `node 18.0.0` of another arch
/// only), Start makes `<work>/_tool`, each `<tool>/` and each `<tool>/<version>/` mount point itself
/// before `docker create`, mode 0777 (a job of any uid may write them); in the host's view each
/// mount point is an empty folder and no `.complete` marker exists anywhere under `<work>/_tool`,
/// so a container job sees a clean miss. Its arguments mount each unit read-only over its mount
/// point, `<work>/_tool/<tool>/<version>`, and nothing at `/gridops-runner-cache/tools`. No
/// per-runner tool folder is made under `tools/runners/`: nothing is copied or moved.
#[tokio::test]
async fn a_socket_runner_gets_empty_writable_mount_points_and_no_marker_in_its_work_folder()
-> Result<()> {
    let scratch = Scratch::new("socket-start")?;
    let cache = RunnerCache::new(scratch.0.join("state"), PLENTY);
    let job = scratch.0.join("job-tools");
    write_tool(&job, "node", "20.1.0", ARCH)?;
    write_tool(&job, "go", "1.22.0", ARCH)?;
    write_tool(&job, "node", "18.0.0", OTHER_ARCH)?;
    cache
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    let environment = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
    let work = scratch.0.join("work").join(environment.to_string());
    fs::create_dir_all(&work)?;
    let tools = work.join("_tool");

    let args = cache.start_args(environment, Some(&work));

    let found = paths(&tools)?;
    let expected: BTreeMap<String, bool> = ["go", "go/1.22.0", "node", "node/20.1.0"]
        .into_iter()
        .map(|path| (path.to_owned(), true))
        .collect();
    ensure!(
        found == expected,
        "in the host's view, {} must hold exactly the agent's empty mount points for the units of the host's arch, and no .complete or other file: {found:?}",
        tools.display()
    );
    for level in [
        tools.clone(),
        tools.join("go"),
        tools.join("go/1.22.0"),
        tools.join("node"),
        tools.join("node/20.1.0"),
    ] {
        ensure!(
            mode(&level)? == 0o777,
            "{} must be mode 0777, so a job of any uid can download into it: {:o}",
            level.display(),
            mode(&level)?
        );
    }

    let store = cache.root().join("tools/store");
    let wanted = [("go", "1.22.0"), ("node", "20.1.0")].map(|(tool, version)| {
        (
            store
                .join(tool)
                .join(version)
                .join(format!("{ARCH}.unit"))
                .display()
                .to_string(),
            tools.join(tool).join(version).display().to_string(),
            true,
        )
    });
    let unit_mounts: Vec<_> = mounts(&args)
        .into_iter()
        .filter(|(_, target, _)| target.starts_with(&format!("{}/", tools.display())))
        .collect();
    ensure!(
        unit_mounts == wanted,
        "Start must mount each unit read-only over its mount point in the work folder, sorted: {args:?}"
    );
    ensure!(
        !args
            .iter()
            .any(|arg| arg.contains("/gridops-runner-cache/tools")),
        "a socket runner must get no second tool cache: {args:?}"
    );
    ensure!(
        fs::symlink_metadata(
            cache
                .root()
                .join("tools/runners")
                .join(environment.to_string())
        )
        .is_err(),
        "a socket runner needs no folder of its own under tools/runners: nothing is copied or moved"
    );
    Ok(())
}
