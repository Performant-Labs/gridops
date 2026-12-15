//! The Cargo half of the package cache's integrity pass (#300): which crates in the shared Cargo
//! home to evict, decided from the files alone. Cargo checks a `.crate` against its index only
//! when it downloads it, and then uses an extracted source folder marked complete as it is. So
//! each `registry/cache/<index>/<name>-<version>.crate` is hashed and compared with the `cksum`
//! Cargo recorded for that version in its own index cache, and a crate that fails is evicted with
//! its extracted `registry/src/<index>/<name>-<version>/`, so Cargo downloads and checks it again.
//!
//! Every job on the machine can write to the Cargo home, so the tree is untrusted: nothing here
//! follows a link, only the exact levels `registry/cache/<index>/<entry>` and
//! `registry/src/<index>/<entry>` are looked at, a link or another unexpected file type there is
//! evicted (never read through), and an unreadable file is a `no-checksum` eviction, never an
//! error. Nothing here deletes anything: the Docker side does, in one throwaway container.

use std::{
    collections::{BTreeSet, HashSet},
    fmt,
    fs::{self, File},
    io::{self, Read as _},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::tree::is_real_dir;
use sha2::{Digest as _, Sha256};

/// `registry/cache`: the downloaded `.crate` files, one folder per index.
const CACHE: &str = "registry/cache";
/// `registry/src`: the extracted sources, one folder per index.
const SRC: &str = "registry/src";
/// `registry/index`: the index caches, one folder per index.
const INDEX: &str = "registry/index";
/// The marker Cargo writes into a source folder once it is fully extracted.
const EXTRACTED_MARKER: &str = ".cargo-ok";
/// Beyond this, an index cache file is not read (one crate's file is a few hundred KB).
const MAX_INDEX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// The `docker run` arguments of the paths to delete stay within this, well under the kernel's
/// limit; what does not fit waits for the next pass.
const MAX_DELETION_ARG_BYTES: usize = 256 * 1024;

/// Why an entry is evicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The `.crate`'s SHA-256 is not the `cksum` its index records for its version.
    HashMismatch,
    /// No checksum could be found for the `.crate` (no index cache file, no line for its version,
    /// an unreadable file), or the entry is not a plain file or folder.
    NoChecksum,
    /// An extracted source folder whose `.crate` is gone.
    OrphanSrc,
}

impl fmt::Display for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::HashMismatch => "hash-mismatch",
            Self::NoChecksum => "no-checksum",
            Self::OrphanSrc => "orphan-src",
        })
    }
}

/// One entry of the Cargo home to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eviction {
    /// Relative to the Cargo home: `registry/cache/<index>/<name>-<version>.crate` or
    /// `registry/src/<index>/<name>-<version>`.
    pub path: PathBuf,
    pub reason: Reason,
    /// The size of the `.crate`, or of the regular files under the source folder (links are not
    /// followed).
    pub bytes: u64,
}

/// The eviction decision over the Cargo home at `cargo_home`: every `.crate` that fails its
/// check, with its extracted source when there is one (both with the crate's reason), and every
/// extracted source whose `.crate` is gone. Synchronous, and it deletes nothing. A Cargo home that
/// is not a real folder (a job may have replaced it with a link) answers nothing.
pub fn evictions(cargo_home: &Path) -> Vec<Eviction> {
    if !is_real_dir(cargo_home) {
        return Vec::new();
    }
    let mut entries = BTreeSet::new();
    for (folder, suffix) in [(CACHE, ".crate"), (SRC, "")] {
        for index in names_in(cargo_home, Path::new(folder), true) {
            let level = Path::new(folder).join(&index);
            for name in names_in(cargo_home, &level, false) {
                if let Some(stem) = name.strip_suffix(suffix).filter(|stem| valid(stem)) {
                    entries.insert((index.clone(), stem.to_owned()));
                }
            }
        }
    }
    entries
        .iter()
        .flat_map(|(index, stem)| check_entry(cargo_home, index, stem))
        .collect()
}

/// The `candidates` an earlier [`evictions`] found that still fail now: each of their crates is
/// checked again (Cargo may have downloaded it again since), and only paths among the candidates
/// are answered.
pub(crate) fn recheck(cargo_home: &Path, candidates: &[Eviction]) -> Vec<Eviction> {
    if !is_real_dir(cargo_home) {
        return Vec::new();
    }
    let wanted: HashSet<&Path> = candidates
        .iter()
        .map(|eviction| eviction.path.as_path())
        .collect();
    let entries: BTreeSet<(String, String)> = candidates
        .iter()
        .filter_map(|eviction| entry_of(&eviction.path))
        .collect();
    entries
        .iter()
        .flat_map(|(index, stem)| check_entry(cargo_home, index, stem))
        .filter(|eviction| wanted.contains(eviction.path.as_path()))
        .collect()
}

/// The paths the deletion container gets after `--`, relative to the Cargo home, and how many of
/// `evictions` (from the first) they cover. Each evicted source that is a real folder has its
/// `.cargo-ok` marker first, so a deletion cut short leaves a folder Cargo extracts again; a
/// source that is a link gets no marker, since a path through it would leave the mount. The
/// paths stay within a bound on their total length; the rest wait for the next pass.
pub(crate) fn deletion_paths(cargo_home: &Path, evictions: &[Eviction]) -> (Vec<String>, usize) {
    let mut paths = Vec::new();
    let mut length = 0_usize;
    for (taken, eviction) in evictions.iter().enumerate() {
        // Never `None` for an eviction of this module, whose paths are made of UTF-8 names.
        let Some(path) = eviction.path.to_str() else {
            continue;
        };
        let mut batch = Vec::with_capacity(2);
        if eviction.path.starts_with(SRC) && is_real_dir(&cargo_home.join(&eviction.path)) {
            batch.push(format!("{path}/{EXTRACTED_MARKER}"));
        }
        batch.push(path.to_owned());
        let added: usize = batch.iter().map(|path| path.len() + 1).sum();
        if !paths.is_empty() && length + added > MAX_DELETION_ARG_BYTES {
            return (paths, taken);
        }
        length += added;
        paths.extend(batch);
    }
    (paths, evictions.len())
}

/// The decision for the one crate `stem` (`<name>-<version>`) of `index`, from its `.crate` and
/// its extracted source, whichever exist.
fn check_entry(cargo_home: &Path, index: &str, stem: &str) -> Vec<Eviction> {
    let crate_path = Path::new(CACHE).join(index).join(format!("{stem}.crate"));
    let src_path = Path::new(SRC).join(index).join(stem);
    let crate_found = entry(cargo_home, Path::new(CACHE), index, &crate_path);
    let src_found = entry(cargo_home, Path::new(SRC), index, &src_path);
    let mut evicted = Vec::new();
    let src_reason = match crate_found {
        None => Some(Reason::OrphanSrc),
        Some(metadata) => {
            let checked = check_crate(cargo_home, index, stem, &crate_path, &metadata);
            if let Some(reason) = checked {
                evicted.push(Eviction {
                    bytes: size(&cargo_home.join(&crate_path), &metadata),
                    path: crate_path,
                    reason,
                });
            }
            checked
        }
    };
    if let Some(metadata) = src_found {
        // A source that is not a real folder is never what Cargo extracted: it goes even when its
        // crate is good.
        let reason = src_reason.or_else(|| (!metadata.is_dir()).then_some(Reason::NoChecksum));
        if let Some(reason) = reason {
            evicted.push(Eviction {
                bytes: size(&cargo_home.join(&src_path), &metadata),
                path: src_path,
                reason,
            });
        }
    }
    evicted
}

/// The `.crate` at `relative` checked against its index: `None` when its SHA-256 is the `cksum`
/// recorded for its version.
fn check_crate(
    cargo_home: &Path,
    index: &str,
    stem: &str,
    relative: &Path,
    metadata: &fs::Metadata,
) -> Option<Reason> {
    if !metadata.is_file() {
        return Some(Reason::NoChecksum);
    }
    let Some(expected) = checksum(cargo_home, index, stem) else {
        return Some(Reason::NoChecksum);
    };
    let Some(actual) = sha256_hex(&cargo_home.join(relative), metadata) else {
        return Some(Reason::NoChecksum);
    };
    (!actual.eq_ignore_ascii_case(&expected)).then_some(Reason::HashMismatch)
}

/// The `cksum` Cargo recorded for `<name>-<version>` in `index`'s cache. A `-` may be in the name
/// and in the version, so each split whose version starts with a digit is tried, and the first
/// whose index file has a line for that very version wins.
fn checksum(cargo_home: &Path, index: &str, stem: &str) -> Option<String> {
    stem.match_indices('-').find_map(|(at, _)| {
        let (name, version) = (&stem[..at], &stem[at + 1..]);
        if name.is_empty() || !version.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let file = index_cache_file(index, name)?;
        let bytes = read_regular(cargo_home, &file, MAX_INDEX_FILE_BYTES)?;
        index_checksum(&bytes, version)
    })
}

/// Where Cargo keeps `name`'s index cache, relative to the Cargo home:
/// `registry/index/<index>/.cache/` then `1/`, `2/`, `3/<first letter>/` or
/// `<first two>/<next two>/`, then the name in lowercase.
fn index_cache_file(index: &str, name: &str) -> Option<PathBuf> {
    if !name.is_ascii() || !valid(name) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let prefix = match lower.len() {
        1 => "1".to_owned(),
        2 => "2".to_owned(),
        3 => format!("3/{}", lower.get(..1)?),
        _ => format!("{}/{}", lower.get(..2)?, lower.get(2..4)?),
    };
    Some(
        Path::new(INDEX)
            .join(index)
            .join(".cache")
            .join(prefix)
            .join(lower),
    )
}

/// One line of the index, as much of it as the check needs.
#[derive(Deserialize)]
struct IndexLine {
    vers: String,
    cksum: String,
}

/// The `cksum` of `version` in an index cache file: a version byte, the index version as a `u32`
/// LE, the etag (or last-modified) and a NUL, then pairs of `<version>` NUL `<json>` NUL.
fn index_checksum(bytes: &[u8], version: &str) -> Option<String> {
    let rest = bytes.get(5..)?;
    let header_end = rest.iter().position(|byte| *byte == 0)?;
    let mut fields = rest.get(header_end + 1..)?.split(|byte| *byte == 0);
    while let (Some(key), Some(line)) = (fields.next(), fields.next()) {
        if key != version.as_bytes() {
            continue;
        }
        if let Ok(line) = serde_json::from_slice::<IndexLine>(line)
            && line.vers == version
        {
            return Some(line.cksum);
        }
    }
    None
}

/// The SHA-256 of the regular file at `path` as lowercase hex, read only if it is still the file
/// `checked` described (not a link or a FIFO swapped in since).
fn sha256_hex(path: &Path, checked: &fs::Metadata) -> Option<String> {
    let mut file = open_regular(path, Some(checked))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => digest.update(buffer.get(..read)?),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let mut hex = String::with_capacity(64);
    for byte in digest.finalize() {
        use fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Some(hex)
}

/// Up to `limit` bytes of the regular file at `relative` under the Cargo home, each folder on the
/// way a real folder; `None` when it is missing, not a regular file, unreadable or larger.
fn read_regular(cargo_home: &Path, relative: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut folder = cargo_home.to_path_buf();
    for component in relative.parent()?.components() {
        folder.push(component);
        if !is_real_dir(&folder) {
            return None;
        }
    }
    let path = cargo_home.join(relative);
    let checked = fs::symlink_metadata(&path).ok()?;
    if !checked.is_file() || checked.len() > limit {
        return None;
    }
    let file = open_regular(&path, Some(&checked))?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// Opens `path` for reading without ever blocking (a FIFO swapped in opens at once), and answers
/// it only when the open file is a regular file and, given `checked`, the very file it described.
pub(super) fn open_regular(path: &Path, checked: Option<&fs::Metadata>) -> Option<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() {
        return None;
    }
    #[cfg(unix)]
    if let Some(checked) = checked {
        use std::os::unix::fs::MetadataExt as _;
        if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
            return None;
        }
    }
    Some(file)
}

/// `O_NONBLOCK` on Linux for the architectures the agent runs on (the crate has no `libc`). On a
/// regular file it changes nothing; it only keeps `open` from waiting on a FIFO for a writer.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(all(
    unix,
    not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))
))]
const O_NONBLOCK: i32 = 0;

/// The metadata of `relative` (an entry of `level/<index>`) without following a link, when
/// `level` and `level/<index>` are real folders.
fn entry(cargo_home: &Path, level: &Path, index: &str, relative: &Path) -> Option<fs::Metadata> {
    let folder = cargo_home.join(level);
    if !is_real_dir(&folder) || !is_real_dir(&folder.join(index)) {
        return None;
    }
    fs::symlink_metadata(cargo_home.join(relative)).ok()
}

/// The bytes the entry at `path` (described by `metadata`, taken without following a link) frees:
/// a regular file's size, the regular files under a real folder (links below it not followed),
/// nothing for anything else.
fn size(path: &Path, metadata: &fs::Metadata) -> u64 {
    if metadata.is_file() {
        metadata.len()
    } else if metadata.is_dir() {
        super::used_bytes(path)
    } else {
        0
    }
}

/// The names in `cargo_home/relative` (a real folder), as UTF-8 single components; with
/// `folders`, only those that are real folders themselves (a link is skipped).
fn names_in(cargo_home: &Path, relative: &Path, folders: bool) -> Vec<String> {
    let mut path = cargo_home.to_path_buf();
    for component in relative.components() {
        path.push(component);
        if !is_real_dir(&path) {
            return Vec::new();
        }
    }
    let Ok(entries) = fs::read_dir(&path) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| !folders || entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| valid(name))
        .collect()
}

/// The `(index, stem)` an eviction path names, when it is one this module makes.
fn entry_of(path: &Path) -> Option<(String, String)> {
    let mut parts = path.iter().map(|part| part.to_str());
    let (Some(Some("registry")), Some(Some(level)), Some(Some(index)), Some(Some(name)), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    let stem = match level {
        "cache" => name.strip_suffix(".crate")?,
        "src" => name,
        _ => return None,
    };
    (valid(index) && valid(stem)).then(|| (index.to_owned(), stem.to_owned()))
}

/// Whether `name` is one plain path component: not empty, `.` or `..`, and without a `/`.
fn valid(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}
