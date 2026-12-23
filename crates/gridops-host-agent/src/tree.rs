//! Folder trees the agent checks and removes: the externals cache ([`crate::docker`]), the runner
//! cache ([`crate::runner_cache`]) and the Playwright cache ([`crate::playwright_cache`]) share
//! these, and none depends on another for them.

use std::{
    ffi::OsStr,
    fmt::Write as _,
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Whether `path` is a folder itself, not a link to one.
pub(crate) fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Opens `path` for reading, and answers it only when the open file is a regular file and, given
/// `checked`, the very file it described. On Linux, where the agent serves runners, it follows no
/// link and never blocks (a FIFO swapped in opens at once).
pub(crate) fn open_regular(path: &Path, checked: Option<&fs::Metadata>) -> Option<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt as _;
        let flags = OFlags::NOFOLLOW.union(OFlags::NONBLOCK);
        options.custom_flags(flags.bits().cast_signed());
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

/// The first symlink under `tree` that is absolute or does not resolve to a path inside `tree`.
/// Links to folders are checked like any other link, not traversed: what one leads to is either
/// outside `tree` (refused) or a folder under `tree` that the walk reaches by its real path.
pub(crate) fn link_out_of(tree: &Path) -> std::io::Result<Option<PathBuf>> {
    let top = std::fs::canonicalize(tree)?;
    let mut pending = vec![tree.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next)? {
            let path = entry?.path();
            let kind = std::fs::symlink_metadata(&path)?.file_type();
            if kind.is_symlink() {
                let inside = !std::fs::read_link(&path)?.is_absolute()
                    && std::fs::canonicalize(&path)
                        .is_ok_and(|resolved| resolved.starts_with(&top));
                if !inside {
                    return Ok(Some(path));
                }
            } else if kind.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(None)
}

/// [`remove_tree_blocking`] on a blocking thread: a cache is hundreds of megabytes in thousands of
/// files, too long a delete for an async worker (as `NativeRuntime` copies its tree).
pub(crate) async fn remove_tree(path: &Path) -> std::io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || remove_tree_blocking(&path)).await?
}

/// Removes `path` and everything in it, if it exists. Folders the image shipped read-only are
/// made writable first when that is what stops it.
pub(crate) fn remove_tree_blocking(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    if std::fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    let mut pending = vec![path.to_path_buf()];
    while let Some(next) = pending.pop() {
        if !is_real_dir(&next) {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o700));
        }
        if let Ok(entries) = std::fs::read_dir(&next) {
            pending.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
    std::fs::remove_dir_all(path)
}

/// Whether `path` is one plain name inside `root` (never `root` itself, `..` or deeper).
pub(crate) fn is_direct_child(path: &Path, root: &Path) -> bool {
    path.parent() == Some(root)
        && matches!(path.components().next_back(), Some(Component::Normal(_)))
}

/// Creates `folder` (and `root`, mode 0755, if missing) with mode 0777 whatever the umask, since
/// it belongs to one runner whose job may run as a non-root user.
pub(crate) fn shared_folder(root: &Path, folder: &Path) -> io::Result<()> {
    fs::create_dir_all(root)?;
    match fs::create_dir(folder) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    if !is_real_dir(folder) {
        return Err(io::Error::other(format!(
            "{} is not a folder",
            folder.display()
        )));
    }
    platform::set_mode(folder, 0o777)
}

/// Creates `path` if it is missing and sets its mtime to now.
pub(crate) fn touch(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .set_modified(SystemTime::now())
}

/// `bytes` as lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The bytes of the files under `root`, links not followed; an unreadable folder counts as empty.
pub(crate) fn tree_bytes(root: &Path) -> u64 {
    let mut total = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

/// The entries of `folder`, none when it cannot be read.
pub(crate) fn children(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

/// The last component of `path`, when it is UTF-8.
pub(crate) fn file_name(path: &Path) -> Option<String> {
    path.file_name().and_then(OsStr::to_str).map(str::to_owned)
}

/// `path` with `suffix` appended to its last component.
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The mtime of `path` itself, a link not followed.
pub(crate) fn modified(path: &Path) -> io::Result<SystemTime> {
    fs::symlink_metadata(path)?.modified()
}

/// Whether `then` is more than `age` before `now`.
pub(crate) fn older_than(now: SystemTime, then: SystemTime, age: Duration) -> bool {
    now.duration_since(then).is_ok_and(|elapsed| elapsed > age)
}

/// Whether `path`, not followed if it is a link, is still the file or folder `identity` was read
/// from: an eviction that listed an entry before taking the lock checks this, since a harvest or
/// a rebuild may have put a new one under the same name meanwhile.
pub(crate) fn still_is(path: &Path, identity: &std::fs::Metadata) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|now| platform::same_file(identity, &now))
}

/// File modes, links and identity, which the caches need and which only Unix has.
#[cfg(unix)]
pub(crate) mod platform {
    use std::{
        fs, io,
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
        path::Path,
    };

    pub(crate) fn mode(metadata: &fs::Metadata) -> u32 {
        metadata.permissions().mode() & 0o777
    }

    pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    pub(crate) fn symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    pub(crate) fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
        a.dev() == b.dev() && a.ino() == b.ino()
    }
}

#[cfg(not(unix))]
pub(crate) mod platform {
    use std::{fs, io, path::Path};

    pub(crate) fn mode(_metadata: &fs::Metadata) -> u32 {
        0o644
    }

    pub(crate) fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
        Ok(())
    }

    pub(crate) fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(crate) fn same_file(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
mod open_tests {
    /// Not even its target is opened: that alone can have an effect, as with a device.
    #[test]
    fn a_link_is_not_opened_and_a_regular_file_is() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let (file, link) = (folder.path().join("file"), folder.path().join("link"));
        std::fs::write(&file, "text")?;
        std::os::unix::fs::symlink(&file, &link)?;
        assert!(super::open_regular(&file, None).is_some());
        assert!(
            super::open_regular(&link, None).is_none(),
            "it was followed"
        );
        Ok(())
    }
}
