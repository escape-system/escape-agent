//! Atomic same-filesystem swap, backup/rollback and filesystem sync helpers.

use std::ffi::OsStr;
#[cfg(unix)]
use std::fs::File;
use std::path::{Path, PathBuf};

use super::plan::is_database_path;

/// Sibling backup path for an existing destination.
#[must_use]
pub(super) fn backup_path_for(destination: &Path, job_id: &str) -> PathBuf {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .unwrap_or_else(|| OsStr::new("target"))
        .to_string_lossy();
    parent.join(format!(".{name}.deploy-rollback-{job_id}"))
}

/// Recovers the destination path from a generated backup path.
pub(super) fn destination_from_backup(backup: &Path, job_id: &str) -> Option<PathBuf> {
    let parent = backup.parent()?;
    let name = backup.file_name()?.to_string_lossy();
    let suffix = format!(".deploy-rollback-{job_id}");
    let stripped = name.strip_prefix('.')?.strip_suffix(&suffix)?;
    if stripped.is_empty() {
        return None;
    }
    Some(parent.join(stripped))
}

/// Whether `path` exists without following symlinks.
#[must_use]
pub(super) fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Removes a file, symlink or directory tree when present.
pub(super) fn remove_path(path: &Path) -> Result<(), String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot inspect `{}`: {error}", path.display())),
    };
    if metadata.file_type().is_dir() {
        std::fs::remove_dir_all(path)
            .map_err(|error| format!("cannot remove directory `{}`: {error}", path.display()))
    } else {
        std::fs::remove_file(path)
            .map_err(|error| format!("cannot remove file `{}`: {error}", path.display()))
    }
}

/// Renames an existing destination aside to `backup` (same filesystem).
pub(super) fn backup_existing(destination: &Path, backup: &Path) -> Result<(), String> {
    if let Some(parent) = backup.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create `{}`: {error}", parent.display()))?;
    }
    std::fs::rename(destination, backup).map_err(|error| {
        format!(
            "cannot back up `{}` to `{}`: {error}",
            destination.display(),
            backup.display()
        )
    })?;
    fsync_parent(backup)
}

/// Fsyncs the staged artifact, creates its destination parent and renames it
/// into place atomically.
pub(super) fn install_staged(staged: &Path, destination: &Path) -> Result<(), String> {
    if let Some(parent) = destination.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create `{}`: {error}", parent.display()))?;
    }
    sync_path(staged)?;
    std::fs::rename(staged, destination).map_err(|error| {
        format!(
            "atomic rename `{}` -> `{}` failed: {error}",
            staged.display(),
            destination.display()
        )
    })?;
    fsync_parent(destination)
}

/// Restores the previous target (or removes a newly installed target).
pub(super) fn restore_previous(destination: &Path, backup: Option<&Path>) -> Result<(), String> {
    if let Some(backup) = backup {
        if path_exists(backup) {
            remove_path(destination)?;
            if let Some(parent) = destination.parent()
                && !parent.exists()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("cannot create `{}`: {error}", parent.display()))?;
            }
            std::fs::rename(backup, destination).map_err(|error| {
                format!(
                    "restore rename `{}` -> `{}` failed: {error}",
                    backup.display(),
                    destination.display()
                )
            })?;
            fsync_parent(destination)?;
        }
    } else {
        remove_path(destination)?;
        if let Some(parent) = destination.parent() {
            let _ = fsync_dir(parent);
        }
    }
    Ok(())
}

/// True when a directory tree contains a SQLite/SQL database or sidecar path.
pub(super) fn directory_contains_database(root: &Path) -> Result<bool, String> {
    if is_database_path(root) {
        return Ok(true);
    }
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("cannot inspect `{}`: {error}", root.display())),
    };
    if !metadata.file_type().is_dir() {
        return Ok(false);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?;
            let path = entry.path();
            if is_database_path(&path) {
                return Ok(true);
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(false)
}

/// Fsyncs a file or recursively syncs a directory tree.
pub(super) fn sync_path(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect `{}`: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    if metadata.file_type().is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            sync_path(&entry)?;
        }
        return fsync_dir(path);
    }
    if metadata.file_type().is_file() {
        fsync_file(path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn fsync_file(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| format!("fsync `{}` failed: {error}", path.display()))
}

// Windows `FlushFileBuffers` (called by `sync_all`) requires a writable handle,
// so the staged file must be opened with write access instead of read-only.
#[cfg(not(unix))]
fn fsync_file(path: &Path) -> Result<(), String> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| format!("fsync `{}` failed: {error}", path.display()))
}

fn fsync_parent(path: &Path) -> Result<(), String> {
    match path.parent() {
        Some(parent) => fsync_dir(parent),
        None => Ok(()),
    }
}

#[cfg(unix)]
fn fsync_dir(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| format!("fsync directory `{}` failed: {error}", path.display()))
}

// Windows rejects `File::open` on directories (`Access is denied`); file fsyncs
// in `sync_path` remain required and still propagate errors.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn fsync_dir(_path: &Path) -> Result<(), String> {
    Ok(())
}
