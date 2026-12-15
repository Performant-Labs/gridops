//! The Go prefetch of the runner cache (#378), end to end against a local stand-in of go.dev and
//! Google's download server: the Go versions a job's checkout asks for are recorded, a round
//! downloads the archive the list names, checks it, extracts it and stores it as a unit through
//! the harvest, and a damaged download stores nothing and is not tried again at once.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context as _, Result, ensure};
use gridops_host_agent::{
    probe::architecture_name,
    runner_cache::{
        RunnerCache,
        go::{GoPrefetch, go_arch},
    },
};
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
};

const GB: u64 = 1024 * 1024 * 1024;

/// A fake Go archive for `version`: `go/bin/go` and `go/VERSION`, as Go's own archives hold them.
fn archive(dir: &Path, version: &str) -> Result<Vec<u8>> {
    let tree = dir.join(format!("tree-{version}"));
    fs::create_dir_all(tree.join("go").join("bin"))?;
    fs::write(
        tree.join("go").join("bin").join("go"),
        format!("#!/bin/sh\necho go version go{version}\n"),
    )?;
    fs::write(tree.join("go").join("VERSION"), format!("go{version}\n"))?;
    let file = dir.join(format!("go{version}.tar.gz"));
    let status = Command::new("tar")
        .arg("-czf")
        .arg(&file)
        .arg("-C")
        .arg(&tree)
        .arg("go")
        .status()?;
    ensure!(status.success(), "tar failed");
    Ok(fs::read(file)?)
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// The stand-in server: the list at `/dl/`, each archive at `/go/<file>`. Counts the list reads
/// and the downloads. An empty list answers 500, as a failing go.dev would.
struct Server {
    base: String,
    downloads: Arc<AtomicUsize>,
    lists: Arc<AtomicUsize>,
}

async fn serve(list: String, files: Vec<(String, Vec<u8>)>) -> Result<Server> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (downloads, lists) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (counted, listed) = (Arc::clone(&downloads), Arc::clone(&lists));
    let files = Arc::new(files);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (files, list, counted, listed) = (
                Arc::clone(&files),
                list.clone(),
                Arc::clone(&counted),
                Arc::clone(&listed),
            );
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                let text = String::from_utf8_lossy(&request);
                let path = text
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let body = if path.starts_with("/dl/") {
                    listed.fetch_add(1, Ordering::SeqCst);
                    (!list.is_empty()).then(|| list.into_bytes())
                } else {
                    files
                        .iter()
                        .find(|(name, _)| path == format!("/go/{name}"))
                        .map(|(_, bytes)| {
                            counted.fetch_add(1, Ordering::SeqCst);
                            bytes.clone()
                        })
                };
                let head = match &body {
                    Some(body) => format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    ),
                    None if path.starts_with("/dl/") => {
                        "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned()
                    }
                    None => {
                        "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned()
                    }
                };
                let _ = stream.write_all(head.as_bytes()).await;
                if let Some(body) = body {
                    let _ = stream.write_all(&body).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok(Server {
        base,
        downloads,
        lists,
    })
}

/// A release entry of go.dev's list for this host's arch.
fn entry(version: &str, bytes: &[u8], sha: &str) -> String {
    let arch = go_arch(architecture_name()).unwrap_or("amd64");
    format!(
        r#"{{"version":"go{version}","stable":true,"files":[{{"filename":"go{version}.linux-{arch}.tar.gz","os":"linux","arch":"{arch}","version":"go{version}","sha256":"{sha}","size":{},"kind":"archive"}}]}}"#,
        bytes.len()
    )
}

fn file_name(version: &str) -> String {
    let arch = go_arch(architecture_name()).unwrap_or("amd64");
    format!("go{version}.linux-{arch}.tar.gz")
}

/// A runner work folder whose checkout's `go.mod` asks for the line 1.27 and the toolchain 1.27.1.
fn work_folder(dir: &Path) -> Result<PathBuf> {
    let work = dir.join("work");
    let checkout = work.join("repo").join("repo");
    fs::create_dir_all(&checkout)?;
    fs::write(
        checkout.join("go.mod"),
        "module m\n\ngo 1.27\n\ntoolchain go1.27.1\n",
    )?;
    Ok(work)
}

fn unit(state: &Path, version: &str) -> PathBuf {
    let arch = architecture_name();
    state
        .join("runner-cache/tools/store/go")
        .join(version)
        .join(format!("{arch}.unit"))
}

fn staging_is_empty(state: &Path) -> bool {
    fs::read_dir(state.join("runner-cache/staging"))
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true)
}

#[tokio::test]
async fn a_requested_go_version_is_fetched_checked_and_stored_once() -> Result<()> {
    if go_arch(architecture_name()).is_none() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let cache = RunnerCache::new(state.clone(), 10 * GB).with_go_prefetch(true);
    let found = cache.record_go_requests(&work_folder(dir.path())?).await?;
    ensure!(
        found == 2,
        "the go and toolchain lines are two requests, not {found}"
    );

    let pinned = archive(dir.path(), "1.27.1")?;
    let newest = archive(dir.path(), "1.27.3")?;
    let list = format!(
        "[{},{}]",
        entry("1.27.3", &newest, &sha256(&newest)),
        entry("1.27.1", &pinned, &sha256(&pinned))
    );
    let server = serve(
        list,
        vec![(file_name("1.27.1"), pinned), (file_name("1.27.3"), newest)],
    )
    .await?;
    let prefetch = GoPrefetch::new(cache.clone()).with_base(&server.base);

    let stored = prefetch.round().await?;
    ensure!(
        stored == 1,
        "the pinned toolchain alone is fetched (it also satisfies 1.27), not {stored} units"
    );
    let arch = architecture_name();
    let unit = unit(&state, "1.27.1");
    let binary = unit.join(arch).join("bin").join("go");
    ensure!(
        fs::read_to_string(&binary)
            .context("the stored go binary")?
            .contains("go1.27.1"),
        "the unit holds the archive's go/ tree as <arch>/"
    );
    ensure!(
        unit.join(format!("{arch}.complete")).is_file(),
        "the unit has the toolkit's marker"
    );
    ensure!(
        unit.with_file_name(format!("{arch}.unit.sha256")).is_file(),
        "the unit has its manifest, so Start mounts it and the hourly pass verifies it"
    );
    ensure!(
        cache
            .held_go_versions()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            == ["1.27.1"],
        "the store holds Go 1.27.1"
    );
    ensure!(
        server.downloads.load(Ordering::SeqCst) == 1,
        "one archive was downloaded"
    );
    ensure!(
        staging_is_empty(&state),
        "the download and extraction leave nothing in staging"
    );

    let again = prefetch.round().await?;
    ensure!(again == 0, "a satisfied request fetches nothing");
    ensure!(
        server.lists.load(Ordering::SeqCst) == 1 && server.downloads.load(Ordering::SeqCst) == 1,
        "with every request satisfied, a round reads neither the list nor an archive"
    );
    Ok(())
}

#[tokio::test]
async fn a_download_that_does_not_match_the_list_stores_nothing_and_backs_off() -> Result<()> {
    if go_arch(architecture_name()).is_none() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let cache = RunnerCache::new(state.clone(), 10 * GB).with_go_prefetch(true);
    cache.record_go_requests(&work_folder(dir.path())?).await?;

    let pinned = archive(dir.path(), "1.27.1")?;
    let list = format!("[{}]", entry("1.27.1", &pinned, &"0".repeat(64)));
    let server = serve(list, vec![(file_name("1.27.1"), pinned)]).await?;
    let prefetch = GoPrefetch::new(cache.clone()).with_base(&server.base);

    let stored = prefetch.round().await?;
    ensure!(
        stored == 0,
        "an archive whose SHA-256 is not the list's is not stored"
    );
    ensure!(
        !unit(&state, "1.27.1").exists(),
        "nothing of it reaches the store"
    );
    ensure!(
        staging_is_empty(&state),
        "the refused download is removed from staging"
    );
    ensure!(
        server.downloads.load(Ordering::SeqCst) == 1,
        "it was downloaded once"
    );

    prefetch.round().await?;
    ensure!(
        server.downloads.load(Ordering::SeqCst) == 1,
        "a version whose download failed is not tried again within the hour"
    );
    ensure!(
        server.lists.load(Ordering::SeqCst) == 1,
        "while a request stays unsatisfied, the list read in the last 6 hours is used again"
    );
    Ok(())
}

/// The real path: go.dev's list and Google's download server, a real Go release (about 70 MB).
/// Run by hand: `cargo test -p gridops-host-agent --test go_prefetch -- --ignored`.
#[tokio::test]
#[ignore = "downloads a real Go release from go.dev"]
async fn a_real_go_release_is_fetched_from_go_dev() -> Result<()> {
    if go_arch(architecture_name()).is_none() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let cache = RunnerCache::new(state.clone(), 10 * GB).with_go_prefetch(true);
    let work = dir.path().join("work");
    let checkout = work.join("repo").join("repo");
    fs::create_dir_all(&checkout)?;
    fs::write(
        checkout.join("go.mod"),
        "module m\n\ngo 1.24\n\ntoolchain go1.24.11\n",
    )?;
    cache.record_go_requests(&work).await?;
    let stored = GoPrefetch::new(cache.clone()).round().await?;
    ensure!(stored == 1, "Go 1.24.11 was stored, not {stored} units");
    let binary = unit(&state, "1.24.11")
        .join(architecture_name())
        .join("bin")
        .join("go");
    let output = Command::new(&binary).arg("version").output()?;
    let printed = String::from_utf8_lossy(&output.stdout);
    ensure!(
        printed.contains("go1.24.11"),
        "the stored go runs: {printed}"
    );
    ensure!(staging_is_empty(&state), "nothing is left in staging");
    Ok(())
}

#[tokio::test]
async fn a_version_that_would_overfill_the_cache_is_not_fetched() -> Result<()> {
    if go_arch(architecture_name()).is_none() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let pinned = archive(dir.path(), "1.27.1")?;
    // Room for the archive, but not for the tree it extracts to beside 90% of the limit.
    let cache = RunnerCache::new(state.clone(), pinned.len() as u64 * 2).with_go_prefetch(true);
    cache.record_go_requests(&work_folder(dir.path())?).await?;
    let list = format!("[{}]", entry("1.27.1", &pinned, &sha256(&pinned)));
    let server = serve(list, vec![(file_name("1.27.1"), pinned)]).await?;

    let stored = GoPrefetch::new(cache.clone())
        .with_base(&server.base)
        .round()
        .await?;
    ensure!(
        stored == 0,
        "nothing is stored past the limit the hourly pass evicts down to"
    );
    ensure!(
        server.downloads.load(Ordering::SeqCst) == 0,
        "the archive is not even downloaded"
    );
    Ok(())
}

#[tokio::test]
async fn with_the_prefetch_off_cleanup_records_nothing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let cache = RunnerCache::new(state.clone(), 10 * GB);
    let found = cache.record_go_requests(&work_folder(dir.path())?).await?;
    ensure!(found == 0, "with the prefetch off no checkout is read");
    ensure!(
        !state.join("runner-cache/go-requests").exists() && cache.go_requests().is_empty(),
        "and no go-requests file is written"
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_list_read_is_not_tried_again_within_the_hour() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let cache = RunnerCache::new(state.clone(), 10 * GB).with_go_prefetch(true);
    cache.record_go_requests(&work_folder(dir.path())?).await?;
    let server = serve(String::new(), Vec::new()).await?;
    let prefetch = GoPrefetch::new(cache.clone()).with_base(&server.base);

    ensure!(
        prefetch.round().await.is_err(),
        "a list read answered 500 fails the round"
    );
    ensure!(
        prefetch.round().await.is_err(),
        "and the next round reports the back-off"
    );
    ensure!(
        server.lists.load(Ordering::SeqCst) == 1,
        "the list is not read again within the hour after a failed read"
    );
    ensure!(
        server.downloads.load(Ordering::SeqCst) == 0,
        "nothing is downloaded"
    );
    Ok(())
}
