//! Folder trees the agent checks and removes: the externals cache ([`crate::docker`]) and the
//! runner cache ([`crate::runner_cache`]) share these, and neither depends on the other for them.

use std::path::{Path, PathBuf};

/// Whether `path` is a folder itself, not a link to one.
pub(crate) fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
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
