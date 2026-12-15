//! The Composer half of the package cache's integrity pass (#391): which entries of the shared
//! Composer cache (`composer/files` and `composer/repo`) to evict, decided from the files alone.
//!
//! Composer checks a cached archive against the `shasum` its lock file records, but Drupal.org
//! and `codeload.github.com` archives usually have an empty one, and Composer uses its cached
//! repository metadata as it is. A file a job cut short or damaged would then fail every later
//! install that reads it. So each archive is checked for the end-of-central-directory record a
//! complete zip ends with, and each metadata file is parsed as JSON. One that fails is evicted,
//! so Composer downloads it again. This catches damage, not a planted file: that is the cache's
//! trust model, the same as npm's and Cargo's.
//!
//! Every job on the machine can write to the cache, so the tree is untrusted: nothing here follows
//! a link, only the exact levels Composer writes are looked at (`files/<vendor>/<package>/<file>`
//! and `repo/<repository>/<file>`). Where Composer makes a folder, anything that is not one is
//! evicted; where it writes a file, anything that is not a plain file (a folder or a link
//! included) is evicted, never read through. An unreadable file is evicted, never an error.
//! Composer's temporary files (a name starting with `.`) are left alone. Nothing here deletes
//! anything: the Docker side does, in one throwaway container.

use std::{
    fmt,
    fs::{self, File},
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

/// The archives, one folder per vendor and package.
const FILES: &str = "files";
/// The repository metadata, one folder per repository.
const REPO: &str = "repo";
/// The signature of a zip's end-of-central-directory record.
const EOCD: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
/// The record is 22 bytes, followed by a comment of at most 65,535 bytes.
const EOCD_SEARCH: u64 = 22 + 65_535;
/// Beyond this, a metadata file is not parsed and is kept (Packagist's largest are a few MB).
const MAX_JSON_BYTES: u64 = 256 * 1024 * 1024;
/// The `docker run` arguments of the paths to delete stay within this, well under the kernel's
/// limit; what does not fit waits for the next pass.
const MAX_DELETION_ARG_BYTES: usize = 256 * 1024;

/// Why an entry is evicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A zip with no end-of-central-directory record: cut short or damaged.
    NotAZip,
    /// A metadata file that is not valid JSON.
    NotJson,
    /// An entry that is not a plain file or folder where Composer writes one, or a file that could
    /// not be read.
    Unexpected,
}

impl fmt::Display for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotAZip => "not-a-zip",
            Self::NotJson => "not-json",
            Self::Unexpected => "unexpected",
        })
    }
}

/// One entry to evict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eviction {
    /// The entry, relative to the Composer cache folder.
    pub path: PathBuf,
    pub reason: Reason,
    /// The bytes of the entry (a file's length; 0 for anything else).
    pub bytes: u64,
}

/// The entries of the Composer cache at `composer` to evict, in walk order. A missing folder has
/// none.
pub fn evictions(composer: &Path) -> Vec<Eviction> {
    let mut evictions = Vec::new();
    for (vendor, kind) in children(composer, Path::new(FILES)) {
        let vendor_path = Path::new(FILES).join(&vendor);
        if !kind.is_dir() {
            evictions.push(unexpected(composer, vendor_path));
            continue;
        }
        for (package, kind) in children(composer, &vendor_path) {
            let package_path = vendor_path.join(&package);
            if !kind.is_dir() {
                evictions.push(unexpected(composer, package_path));
                continue;
            }
            for (file, _) in children(composer, &package_path) {
                evictions.extend(check(composer, &package_path.join(file)));
            }
        }
    }
    for (repository, kind) in children(composer, Path::new(REPO)) {
        let repository_path = Path::new(REPO).join(&repository);
        if !kind.is_dir() {
            evictions.push(unexpected(composer, repository_path));
            continue;
        }
        for (file, _) in children(composer, &repository_path) {
            evictions.extend(check(composer, &repository_path.join(file)));
        }
    }
    evictions
}

/// The `candidates` that still fail their check now, decided as the walk decides them: under the
/// lock, Composer may have replaced one since. A candidate whose folders on the way are no longer
/// all real folders is dropped (the next walk finds the folder that changed).
pub fn recheck(composer: &Path, candidates: &[Eviction]) -> Vec<Eviction> {
    candidates
        .iter()
        .filter_map(|candidate| {
            let mut folder = composer.to_path_buf();
            for component in candidate.path.parent()?.components() {
                folder.push(component);
                if !crate::tree::is_real_dir(&folder) {
                    return None;
                }
            }
            if is_folder_level(&candidate.path) {
                // Where Composer makes a folder, anything else is evicted.
                let kind = fs::symlink_metadata(composer.join(&candidate.path)).ok()?;
                (!kind.is_dir()).then(|| unexpected(composer, candidate.path.clone()))
            } else {
                check(composer, &candidate.path)
            }
        })
        .collect()
}

/// Whether `relative` is at a level where Composer makes a folder: `files/<vendor>`,
/// `files/<vendor>/<package>` or `repo/<repository>`. Anything deeper is a file level.
fn is_folder_level(relative: &Path) -> bool {
    let mut components = relative.components();
    let top = components.next().map(|top| top.as_os_str().to_owned());
    let depth = 1 + components.count();
    match top.as_deref().and_then(|top| top.to_str()) {
        Some(FILES) => depth <= 3,
        Some(REPO) => depth <= 2,
        _ => false,
    }
}

/// The paths to pass to `rm -rf --`, relative to the Composer cache folder, and how many of
/// `evictions` they cover, within [`MAX_DELETION_ARG_BYTES`].
pub fn deletion_paths(evictions: &[Eviction]) -> (Vec<String>, usize) {
    let mut paths = Vec::new();
    let mut bytes = 0_usize;
    for eviction in evictions {
        let path = eviction.path.to_string_lossy().into_owned();
        bytes = bytes.saturating_add(path.len() + 1);
        if bytes > MAX_DELETION_ARG_BYTES {
            break;
        }
        paths.push(path);
    }
    let covered = paths.len();
    (paths, covered)
}

/// The eviction of the file at `relative`, if it fails its check: a link or another file type
/// is evicted, a `.zip` must end with a zip's directory record, a `.json` must parse. A name
/// starting with `.` (a temporary file) and other kinds of archive are kept.
fn check(composer: &Path, relative: &Path) -> Option<Eviction> {
    let name = relative.file_name()?.to_string_lossy().into_owned();
    if name.starts_with('.') {
        return None;
    }
    let path = composer.join(relative);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return None;
    };
    if !metadata.is_file() {
        return Some(unexpected(composer, relative.to_path_buf()));
    }
    let evict = |reason| {
        Some(Eviction {
            path: relative.to_path_buf(),
            reason,
            bytes: metadata.len(),
        })
    };
    let extension = |wanted: &str| {
        Path::new(&name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
    };
    if extension("zip") {
        match ends_like_a_zip(&path, &metadata) {
            Ok(true) => None,
            Ok(false) => evict(Reason::NotAZip),
            Err(_) => evict(Reason::Unexpected),
        }
    } else if extension("json") {
        if metadata.len() > MAX_JSON_BYTES {
            return None;
        }
        match read_regular(&path, &metadata) {
            Ok(bytes) if serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_ok() => None,
            Ok(_) => evict(Reason::NotJson),
            Err(_) => evict(Reason::Unexpected),
        }
    } else {
        None
    }
}

/// Whether the file ends with a zip's end-of-central-directory record: its signature in the last
/// [`EOCD_SEARCH`] bytes, followed by exactly the record's 18 bytes and its declared comment.
fn ends_like_a_zip(path: &Path, checked: &fs::Metadata) -> io::Result<bool> {
    let mut file = open_regular(path, checked)?;
    let length = checked.len();
    if length < 22 {
        return Ok(false);
    }
    let start = length.saturating_sub(EOCD_SEARCH);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(EOCD_SEARCH).read_to_end(&mut tail)?;
    Ok((0..=tail.len().saturating_sub(22)).rev().any(|at| {
        tail.get(at..at + 4) == Some(&EOCD[..])
            && tail
                .get(at + 20..at + 22)
                .map(|comment| usize::from(u16::from_le_bytes([comment[0], comment[1]])))
                .is_some_and(|comment| at + 22 + comment == tail.len())
    }))
}

/// The file's bytes, read only while it is still the plain file `checked` describes.
fn read_regular(path: &Path, checked: &fs::Metadata) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path, checked)?
        .take(MAX_JSON_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The file, opened only while it is still the plain file `checked` describes (a link or FIFO
/// swapped in since is refused), as the Cargo half opens its files.
fn open_regular(path: &Path, checked: &fs::Metadata) -> io::Result<File> {
    super::cargo::open_regular(path, Some(checked))
        .ok_or_else(|| io::Error::other("not the plain file that was checked"))
}

/// An `Unexpected` eviction of the entry at `relative`.
fn unexpected(composer: &Path, relative: PathBuf) -> Eviction {
    let bytes = fs::symlink_metadata(composer.join(&relative))
        .ok()
        .filter(fs::Metadata::is_file)
        .map_or(0, |metadata| metadata.len());
    Eviction {
        path: relative,
        reason: Reason::Unexpected,
        bytes,
    }
}

/// The entries of the folder at `relative` (not followed if it is a link), sorted, each with its
/// own type (not followed). Names starting with `.` are skipped: Composer's temporary files.
fn children(composer: &Path, relative: &Path) -> Vec<(String, fs::FileType)> {
    let folder = composer.join(relative);
    if !crate::tree::is_real_dir(&folder) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut children: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            if name.starts_with('.') {
                return None;
            }
            Some((name, entry.file_type().ok()?))
        })
        .collect();
    children.sort_by(|left, right| left.0.cmp(&right.0));
    children
}
