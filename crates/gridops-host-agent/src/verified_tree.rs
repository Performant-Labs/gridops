//! Verified trees, the mechanics the runner cache's tool store ([`crate::runner_cache`], #299) and
//! the Playwright cache ([`crate::playwright_cache`], #304) share: copying a folder tree while
//! hashing every file, its manifest (written and checked by one code path), harvesting a runner's
//! folder into agent-owned staging and renaming it into a store, the lifecycle of the per-runner
//! folders and the staging, and eviction of a store entry a runner container may still mount
//! (#357, #365): it is renamed aside into `evicted/` and deleted once no container mounts it.
//!
//! A manifest lists one line per folder (`d <path>`), file (`f <mode> <sha256> <path>`) and link
//! (`l <sha256 of its target> <path>`), sorted by path, after a first line holding the SHA-256 of
//! those lines.
//!
//! Nothing here takes a lock or logs: each cache holds its own lock around these calls and writes
//! its own log lines. Everything is parameterised by paths.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use sha2::{Digest as _, Sha256};

use crate::tree::{
    children, file_name, hex, is_real_dir, link_out_of, modified, older_than, platform,
    remove_tree, remove_tree_blocking, tree_bytes,
};

/// A runner's own folder with no container is removed once it is this old.
pub(crate) const ORPHAN_AFTER: Duration = Duration::from_hours(1);
/// Staging older than this is left by a crash, not by work in progress.
pub(crate) const STAGING_STALE_AFTER: Duration = Duration::from_hours(2);

/// Why an entry left a cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Its content does not match what was recorded, or could not be read.
    HashMismatch,
    /// Nothing was recorded for it.
    NoManifest,
    /// An action archive no runner looked up for a while (the runner cache only).
    Unused,
    /// It reached its age limit.
    Expired,
    /// The cache was over its limit.
    OverCap,
}

impl Reason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::HashMismatch => "hash-mismatch",
            Self::NoManifest => "no-manifest",
            Self::Unused => "unused",
            Self::Expired => "expired",
            Self::OverCap => "over-cap",
        }
    }
}

/// What one hourly pass did, logged as its summary line.
#[derive(Debug, Default)]
pub(crate) struct PassSummary {
    pub(crate) evicted: usize,
    pub(crate) freed_bytes: u64,
    pub(crate) runner_folders_removed: usize,
    pub(crate) used_bytes: u64,
}

impl PassSummary {
    /// Counts one eviction of `bytes`.
    pub(crate) fn add(&mut self, bytes: u64) {
        self.evicted += 1;
        self.freed_bytes = self.freed_bytes.saturating_add(bytes);
    }
}

/// Why a copy failed: a source that must not be used (refused, unreadable, or not what its
/// manifest says), or a target that could not be written.
#[derive(Debug)]
pub(crate) enum CopyError {
    Source(Reason),
    Target(io::Error),
}

/// One node of an entry, as its manifest lists it.
enum Node {
    Folder,
    File { mode: u32, sha256: String },
    Link { sha256: String },
}

impl Node {
    fn line(&self, path: &str) -> String {
        match self {
            Self::Folder => format!("d {path}"),
            Self::File { mode, sha256 } => format!("f {mode:04o} {sha256} {path}"),
            Self::Link { sha256 } => format!("l {sha256} {path}"),
        }
    }
}

/// Walks `source` without following a link and, with `target`, copies it there while hashing
/// every file: links are recreated with the same target, files get the source's permission bits.
/// The top-level names in `skip` are neither copied nor listed, whatever they are. Answers the
/// manifest's lines, sorted by path. An absolute link, anything that is not a file, folder or
/// link, a name that is not UTF-8 or holds a line break, or a file swapped between being listed
/// and opened is [`CopyError::Source`]; so is any read error.
fn copy_tree(source: &Path, target: Option<&Path>, skip: &[&str]) -> Result<String, CopyError> {
    let refused = |_| CopyError::Source(Reason::HashMismatch);
    if let Some(target) = target {
        fs::create_dir(target).map_err(CopyError::Target)?;
    }
    let mut lines = BTreeMap::new();
    let mut pending = vec![String::new()];
    while let Some(relative) = pending.pop() {
        let folder = source.join(&relative);
        let mut entries: Vec<_> = fs::read_dir(&folder)
            .map_err(refused)?
            .collect::<io::Result<_>>()
            .map_err(refused)?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            if relative.is_empty() && skip.iter().any(|skipped| name == **skipped) {
                continue;
            }
            let Some(name) = name.to_str().filter(|name| !name.contains(['\n', '\r'])) else {
                return Err(CopyError::Source(Reason::HashMismatch));
            };
            let path = if relative.is_empty() {
                name.to_owned()
            } else {
                format!("{relative}/{name}")
            };
            let from = source.join(&path);
            let to = target.map(|target| target.join(&path));
            let metadata = fs::symlink_metadata(&from).map_err(refused)?;
            let kind = metadata.file_type();
            let node = if kind.is_symlink() {
                let link = fs::read_link(&from).map_err(refused)?;
                if link.is_absolute() {
                    return Err(CopyError::Source(Reason::HashMismatch));
                }
                if let Some(to) = &to {
                    platform::symlink(&link, to).map_err(CopyError::Target)?;
                }
                Node::Link {
                    sha256: hex(&Sha256::digest(link.as_os_str().as_encoded_bytes())),
                }
            } else if kind.is_dir() {
                if let Some(to) = &to {
                    fs::create_dir(to).map_err(CopyError::Target)?;
                }
                pending.push(path.clone());
                Node::Folder
            } else if kind.is_file() {
                let mode = platform::mode(&metadata);
                let sha256 = copy_file(&from, &metadata, to.as_deref(), mode)?;
                Node::File { mode, sha256 }
            } else {
                return Err(CopyError::Source(Reason::HashMismatch));
            };
            lines.insert(path.clone(), node.line(&path));
        }
    }
    Ok(lines.into_values().fold(String::new(), |mut text, line| {
        text.push_str(&line);
        text.push('\n');
        text
    }))
}

/// Hashes `from` (and copies it to `to`, with `mode`), refusing a file that is not the one
/// `listed` describes: one swapped for another, a link or a special file after it was listed.
fn copy_file(
    from: &Path,
    listed: &fs::Metadata,
    to: Option<&Path>,
    mode: u32,
) -> Result<String, CopyError> {
    let refused = |_| CopyError::Source(Reason::HashMismatch);
    let mut file = fs::File::open(from).map_err(refused)?;
    let opened = file.metadata().map_err(refused)?;
    if !opened.is_file() || !platform::same_file(listed, &opened) {
        return Err(CopyError::Source(Reason::HashMismatch));
    }
    let mut out = match to {
        Some(to) => Some(
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(to)
                .map_err(CopyError::Target)?,
        ),
        None => None,
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(refused)?;
        if read == 0 {
            break;
        }
        let chunk = buffer.get(..read).unwrap_or_default();
        hasher.update(chunk);
        if let Some(out) = out.as_mut() {
            out.write_all(chunk).map_err(CopyError::Target)?;
        }
    }
    if let (Some(out), Some(to)) = (out, to) {
        out.sync_all().map_err(CopyError::Target)?;
        drop(out);
        platform::set_mode(to, mode).map_err(CopyError::Target)?;
    }
    Ok(hex(&hasher.finalize()))
}

/// The manifest of an entry whose lines are `listing`: their SHA-256, then the lines.
fn manifest_text(listing: &str) -> String {
    format!("{}\n{listing}", hex(&Sha256::digest(listing.as_bytes())))
}

/// Whether `manifest` (read from disk) is intact and lists exactly `listing`.
fn manifest_matches(manifest: &str, listing: &str) -> bool {
    manifest.split_once('\n').is_some_and(|(hash, recorded)| {
        recorded == listing && hash == hex(&Sha256::digest(recorded.as_bytes()))
    })
}

/// The pass's check of a store entry: hashes it, without copying, against its manifest.
pub(crate) fn verify_entry(dir: &Path, manifest: &Path) -> Result<(), CopyError> {
    let recorded =
        fs::read_to_string(manifest).map_err(|_| CopyError::Source(Reason::HashMismatch))?;
    let listing = copy_tree(dir, None, &[])?;
    if manifest_matches(&recorded, &listing) {
        Ok(())
    } else {
        Err(CopyError::Source(Reason::HashMismatch))
    }
}

/// Harvest's copy of a runner's entry `source` into `<staging>/entry`, with its manifest in
/// `<staging>/manifest`, leaving out the top-level names in `skip`. The staged copy is the agent's
/// own, so its links are checked there: one that does not resolve inside it refuses the entry.
pub(crate) fn stage_harvest(source: &Path, staging: &Path, skip: &[&str]) -> Result<(), CopyError> {
    let entry = staging.join("entry");
    let listing = copy_tree(source, Some(&entry), skip)?;
    match link_out_of(&entry) {
        Ok(None) => {}
        Ok(Some(_)) => return Err(CopyError::Source(Reason::HashMismatch)),
        Err(error) => return Err(CopyError::Target(error)),
    }
    fs::write(staging.join("manifest"), manifest_text(&listing)).map_err(CopyError::Target)
}

/// Renames a staged harvest into the store, the entry before its manifest (so an entry is never
/// listed by a manifest before it is whole). Answers false when the store got the entry meanwhile.
pub(crate) fn place_harvest(staging: &Path, target: &Path, manifest: &Path) -> io::Result<bool> {
    if fs::symlink_metadata(target).is_ok() || fs::symlink_metadata(manifest).is_ok() {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(staging.join("entry"), target)?;
    fs::rename(staging.join("manifest"), manifest)?;
    Ok(true)
}

/// The bytes of a store entry `dir` and its `manifest`.
pub(crate) fn entry_bytes(dir: &Path, manifest: &Path) -> u64 {
    tree_bytes(dir).saturating_add(
        fs::symlink_metadata(manifest)
            .ok()
            .filter(fs::Metadata::is_file)
            .map_or(0, |metadata| metadata.len()),
    )
}

/// Deletes a store entry `dir` and its `manifest`.
pub(crate) fn remove_entry(dir: &Path, manifest: &Path) {
    let _ = remove_tree_blocking(dir);
    let _ = fs::remove_file(manifest);
}

/// A fresh, empty folder `<staging>/<kind>-<id>` for the agent's own work in progress.
pub(crate) fn new_staging(staging: &Path, kind: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(staging)?;
    let folder = staging.join(format!("{kind}-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&folder)?;
    Ok(folder)
}

/// Renames each runner folder under `runners` older than [`ORPHAN_AFTER`] whose environment is
/// not in `owned` (the environments with a container of the agent, in any state) to `removing/`,
/// calling `moved` with each folder's old path, and answers how many. The caller holds its cache's
/// lock, and then removes everything in `removing/` outside it.
pub(crate) fn move_stale_aside(
    runners: &Path,
    removing: &Path,
    owned: &HashSet<String>,
    mut moved: impl FnMut(&Path),
) -> io::Result<usize> {
    let now = SystemTime::now();
    let mut count = 0;
    for folder in children(runners) {
        let Some(name) = file_name(&folder) else {
            continue;
        };
        let stale = is_real_dir(&folder)
            && !owned.contains(&name)
            && modified(&folder).is_ok_and(|made| older_than(now, made, ORPHAN_AFTER));
        if stale {
            fs::create_dir_all(removing)?;
            fs::rename(
                &folder,
                removing.join(format!("{name}-{}", uuid::Uuid::new_v4().simple())),
            )?;
            moved(&folder);
            count += 1;
        }
    }
    Ok(count)
}

/// Removes every folder in `staging` older than [`STAGING_STALE_AFTER`].
pub(crate) async fn remove_stale_staging(staging: &Path, now: SystemTime) {
    for folder in children(staging) {
        if modified(&folder).is_ok_and(|made| older_than(now, made, STAGING_STALE_AFTER)) {
            let _ = remove_tree(&folder).await;
        }
    }
}

/// A store entry evicted while a runner container may still mount it: its folder, moved aside into
/// `evicted/`, and the store path runners mounted it from.
pub(crate) struct Eviction {
    /// The entry's path relative to the store, `/`-separated: `<browser>-<revision>` for the
    /// Playwright cache, `<tool>/<version>/<arch>.unit` for the runner cache's tool store.
    pub(crate) name: String,
    pub(crate) folder: PathBuf,
    source: PathBuf,
}

impl Eviction {
    /// `<store>/<name>`: the source a runner container's mount of the entry names. Docker keeps
    /// reporting the source as it was configured after the folder is moved aside.
    pub(crate) fn source(&self) -> &Path {
        &self.source
    }
}

/// Takes the entry `<store>/<name>` (`name` relative, `/`-separated) out of the store by renaming
/// it to `<evicted>/<parent of name>/<leaf>-<id>`, so the aside folder records its source without
/// ambiguity: `evicted/<browser>-<revision>-<id>` for a Playwright entry,
/// `evicted/<tool>/<version>/<arch>.unit-<id>` for a tool unit. Nothing in it is deleted or
/// copied: a bind mount keeps referring to the renamed folder. Both folders are in one cache, so
/// this is one rename on one file system.
pub(crate) fn move_aside(store: &Path, evicted: &Path, name: &str) -> io::Result<()> {
    let relative = Path::new(name);
    let leaf = relative
        .file_name()
        .and_then(|leaf| leaf.to_str())
        .ok_or_else(|| io::Error::other(format!("{name} names no store entry")))?;
    let parent = evicted.join(relative.parent().unwrap_or_else(|| Path::new("")));
    fs::create_dir_all(&parent)?;
    fs::rename(
        store.join(relative),
        parent.join(format!("{leaf}-{}", uuid::Uuid::new_v4().simple())),
    )
}

/// The evicted entries waiting in `evicted`, each `depth` levels down (1 for the Playwright cache,
/// 3 for the tool store), with the store path it was moved from. Only real folders count, and
/// links are never followed. The `-<id>` that [`move_aside`] adds has no `-`, so the last `-` of
/// the folder's name ends the entry's own name.
pub(crate) fn evictions(store: &Path, evicted: &Path, depth: usize) -> Vec<Eviction> {
    let mut found = Vec::new();
    let mut pending = vec![(evicted.to_path_buf(), String::new(), 0_usize)];
    while let Some((folder, prefix, level)) = pending.pop() {
        for child in children(&folder) {
            let Some(child_name) = file_name(&child).filter(|_| is_real_dir(&child)) else {
                continue;
            };
            if level + 1 < depth {
                pending.push((child, format!("{prefix}{child_name}/"), level + 1));
                continue;
            }
            let leaf = child_name
                .rsplit_once('-')
                .map_or(child_name.as_str(), |(leaf, _)| leaf);
            let name = format!("{prefix}{leaf}");
            found.push(Eviction {
                source: store.join(&name),
                name,
                folder: child,
            });
        }
    }
    found
}

/// Deletes each of `evictions` whose source is not in `mounted` (the sources that a container of
/// the agent, in any state, mounts, listed after `evictions` was), then removes the folders of
/// `evicted` that the deletion left empty. Calls `deleted` with each one it tried and how that
/// went, and answers how many still wait. Needs no lock: only the hourly pass that calls it evicts.
pub(crate) async fn remove_unmounted(
    evicted: &Path,
    evictions: Vec<Eviction>,
    mounted: &HashSet<PathBuf>,
    mut deleted: impl FnMut(&Eviction, io::Result<()>),
) -> usize {
    let mut waiting = 0_usize;
    for eviction in evictions {
        if mounted.contains(&eviction.source) {
            waiting += 1;
            continue;
        }
        let removed = remove_tree(&eviction.folder).await;
        let mut parent = eviction.folder.parent();
        while let Some(folder) =
            parent.filter(|folder| folder.starts_with(evicted) && *folder != evicted)
        {
            if fs::remove_dir(folder).is_err() {
                break;
            }
            parent = folder.parent();
        }
        deleted(&eviction, removed);
    }
    waiting
}
