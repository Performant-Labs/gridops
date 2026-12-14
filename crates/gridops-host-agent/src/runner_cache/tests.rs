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

/// #365 req 2, req 3 (the marker rule), req 4 and A finding 5, a runner sharing the socket: with
/// `node 20.1.0` and `go 1.22.0` of the host's arch in the store (and `node 18.0.0` of another arch
/// only), Start makes `<work>/_tool`, each `<tool>/` and each `<tool>/<version>/` mount point itself
/// before `docker create`, mode 0777 (a job of any uid may write them); in the host's view each
/// mount point is an empty folder and no `.complete` marker exists anywhere under `<work>/_tool`,
/// so a container job sees a clean miss. Its arguments mount each unit over its mount point,
/// `<work>/_tool/<tool>/<version>`, through an overlay volume whose upper and work folders are the
/// runner's own in `tools/overlays/<environment>/` (#377), and nothing at
/// `/gridops-runner-cache/tools`. No per-runner tool folder is made under `tools/runners/`: nothing
/// is copied or moved.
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
    let overlays = cache
        .root()
        .join("tools/overlays")
        .join(environment.to_string());
    let wanted: Vec<String> = [("go", "1.22.0"), ("node", "20.1.0")]
        .iter()
        .map(|(tool, version)| {
            let overlay = overlays.join(tool).join(version);
            format!(
                "type=volume,target={}/{tool}/{version},volume-driver=local,volume-nocopy,volume-label=io.gridops.fleet.environment={environment},volume-opt=type=overlay,volume-opt=device=overlay,\"volume-opt=o=lowerdir={},upperdir={},workdir={}\"",
                tools.display(),
                store
                    .join(tool)
                    .join(version)
                    .join(format!("{ARCH}.unit"))
                    .display(),
                overlay.join("upper").display(),
                overlay.join("work").display(),
            )
        })
        .collect();
    let unit_mounts: Vec<String> = args
        .windows(2)
        .filter(|pair| {
            pair[0] == "--mount" && pair[1].contains(&format!("target={}/", tools.display()))
        })
        .map(|pair| pair[1].clone())
        .collect();
    ensure!(
        unit_mounts == wanted,
        "Start must mount each unit, sorted, over its mount point in the work folder through an overlay volume the daemon makes: the unit read-only below, the runner's own upper and work folders above (#377): {args:?}"
    );
    let found_overlays = paths(&overlays)?;
    let expected_overlays: BTreeMap<String, bool> = [
        "go",
        "go/1.22.0",
        "go/1.22.0/upper",
        "go/1.22.0/work",
        "node",
        "node/20.1.0",
        "node/20.1.0/upper",
        "node/20.1.0/work",
    ]
    .into_iter()
    .map(|path| (path.to_owned(), true))
    .collect();
    ensure!(
        found_overlays == expected_overlays,
        "Start must make each unit's empty upper and work folders in the runner's overlay folder, outside its tool cache: {found_overlays:?}"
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

/// #377: the lower folders of the agent's overlay volumes, read from `docker volume inspect`'s
/// `o` options, one volume per line; a line with no `lowerdir` (a volume of another kind) gives
/// none, and stacked lower folders (`a:b`) each count.
#[test]
fn overlay_lower_folders_reads_each_volumes_lowerdir() {
    let options = "lowerdir=/s/node/20.1.0/x64.unit,upperdir=/o/e/node/20.1.0/upper,workdir=/o/e/node/20.1.0/work\n\
        \n\
        size=10m\n\
        lowerdir=/s/a:/s/b,upperdir=/u,workdir=/w\n";
    assert_eq!(
        super::overlay_lower_folders(options),
        ["/s/node/20.1.0/x64.unit", "/s/a", "/s/b"].map(PathBuf::from)
    );
}

/// #377: a unit whose path the overlay's `o` option cannot carry (it would split at a `,` or a
/// `:`) is not mounted through an overlay, whose options Docker would misread, but read-only as
/// in #365.
#[tokio::test]
async fn a_unit_path_the_overlay_option_cannot_carry_falls_back_to_a_read_only_bind() -> Result<()>
{
    let scratch = Scratch::new("odd,path:")?;
    let cache = RunnerCache::new(scratch.0.join("state"), PLENTY);
    let job = scratch.0.join("job-tools");
    write_tool(&job, "node", "20.1.0", ARCH)?;
    cache
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    let environment = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
    let args = cache.runner_args(environment, false);
    let unit = cache
        .root()
        .join("tools/store/node/20.1.0")
        .join(format!("{ARCH}.unit"));
    let wanted = format!(
        "type=bind,source={},target=/gridops-runner-cache/tools/node/20.1.0,readonly",
        unit.display()
    );
    ensure!(
        args.contains(&wanted) && !args.iter().any(|arg| arg.contains("type=volume")),
        "a unit under a path with `,` or `:` must be mounted read-only, never through an overlay: {args:?}"
    );
    Ok(())
}

/// Runs `program` with `args`, answering its stdout; fails with its stderr.
fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new(program).args(args).output()?;
    ensure!(
        output.status.success(),
        "{program} {args:?} failed\n--- stdout\n{}\n--- stderr\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Every path under `root` with what it is: a file's mode and SHA-256, a link's target, a
/// folder's mode. Two equal digests mean byte-identical trees.
fn digest(root: &Path) -> Result<BTreeMap<String, String>> {
    use sha2::{Digest as _, Sha256};
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder)? {
            let path = entry?.path();
            let metadata = fs::symlink_metadata(&path)?;
            let mode = metadata.permissions().mode() & 0o7777;
            let what = if metadata.file_type().is_symlink() {
                format!("link {}", fs::read_link(&path)?.display())
            } else if metadata.is_dir() {
                pending.push(path.clone());
                format!("folder {mode:o}")
            } else {
                format!("file {mode:o} {:x}", Sha256::digest(fs::read(&path)?))
            };
            found.insert(path.strip_prefix(root)?.display().to_string(), what);
        }
    }
    Ok(found)
}

/// #377 on a real Docker daemon: Node and Python harvested into the store from their official
/// images, a runner made by Start's own arguments runs `npm install --global` with the cached
/// Node and `pip install` into the cached Python's prefix. Both succeed, the installs land in the
/// runner's upper folders, the store is byte-identical afterwards, and `docker run --rm` leaves no
/// overlay volume behind. Needs Docker and the network: `cargo test -- --ignored`.
#[tokio::test]
#[ignore = "needs a real Docker daemon and the network"]
async fn a_job_installs_into_cached_node_and_python_through_overlays_and_the_store_stays_identical()
-> Result<()> {
    let scratch = Scratch::new("real-overlay")?;
    let job = scratch.0.join("job-tools");
    let tools = [
        ("node:24-bookworm-slim", "node", "24.0.0"),
        ("python:3.12-slim-bookworm", "Python", "3.12.0"),
    ];
    for (image, tool, version) in tools {
        run("docker", &["pull", "-q", image])?;
        let entry = job.join(tool).join(version).join(ARCH);
        fs::create_dir_all(&entry)?;
        let id = run("docker", &["create", image])?.trim().to_owned();
        let copied = run(
            "docker",
            &[
                "cp",
                &format!("{id}:/usr/local/."),
                &entry.display().to_string(),
            ],
        );
        run("docker", &["rm", &id])?;
        copied?;
        // The image's own absolute links (yarn, nodejs) are no part of a setup-* download, and
        // harvest refuses an entry holding one.
        let mut pending = vec![entry.clone()];
        while let Some(folder) = pending.pop() {
            for child in fs::read_dir(&folder)? {
                let path = child?.path();
                let metadata = fs::symlink_metadata(&path)?;
                if metadata.file_type().is_symlink() {
                    if fs::read_link(&path)?.is_absolute() {
                        fs::remove_file(&path)?;
                    }
                } else if metadata.is_dir() {
                    pending.push(path);
                }
            }
        }
        fs::write(
            job.join(tool)
                .join(version)
                .join(format!("{ARCH}.complete")),
            "",
        )?;
    }
    let cache = RunnerCache::new(scratch.0.join("state"), PLENTY);
    let stored = cache
        .harvest(&job)
        .await
        .map_err(|error| anyhow!("harvest: {error:?}"))?;
    ensure!(
        stored == 2,
        "both tools must be harvested into the store: {stored}"
    );
    let store = cache.root().join("tools/store");
    let before = digest(&store)?;
    let environment = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
    let args = cache.start_args(environment, None);

    let script = "set -e
T=/gridops-runner-cache/tools
export PATH=$T/node/24.0.0/x64/bin:$PATH
npm install --global --ignore-scripts --no-audit --no-fund is-number@7.0.0
test -f $T/node/24.0.0/x64/lib/node_modules/is-number/package.json
$T/Python/3.12.0/x64/bin/python3 -m pip install --no-cache-dir --disable-pip-version-check six==1.16.0
$T/Python/3.12.0/x64/bin/python3 -c 'import six; print(six.__file__)'";
    let mut docker_args = vec!["run", "--rm"];
    docker_args.extend(args.iter().map(String::as_str));
    docker_args.extend(["python:3.12-slim-bookworm", "bash", "-c", script]);
    let job_run = run("docker", &docker_args);

    let after = digest(&store);
    let overlays = cache
        .root()
        .join("tools/overlays")
        .join(environment.to_string());
    let installed = [
        overlays.join("node/24.0.0/upper/x64/lib/node_modules/is-number/package.json"),
        overlays.join("Python/3.12.0/upper/x64/lib/python3.12/site-packages/six.py"),
    ]
    .map(|path| path.exists());
    let volumes = run(
        "docker",
        &[
            "volume",
            "ls",
            "-q",
            "--filter",
            &format!("label={}={environment}", super::OVERLAY_LABEL),
        ],
    );
    // The job's files are root's: remove them with a container, so the scratch folder can go.
    let tools_root = cache.root().join("tools");
    run(
        "docker",
        &[
            "run",
            "--rm",
            "-v",
            &format!("{}:/t", tools_root.display()),
            "python:3.12-slim-bookworm",
            "rm",
            "-rf",
            "/t/overlays",
            "/t/runners",
        ],
    )?;

    let output = job_run?;
    ensure!(
        output.contains("site-packages/six.py"),
        "the job's installs must succeed: {output}"
    );
    ensure!(
        installed == [true, true],
        "npm's and pip's installs must land in the runner's upper folders: {installed:?}"
    );
    ensure!(
        after? == before,
        "the store must be byte-identical after the job wrote into both cached tools"
    );
    ensure!(
        volumes?.trim().is_empty(),
        "docker run --rm must leave no overlay volume of the runner behind"
    );
    Ok(())
}
