//! Recursive staging copies with exclusions, permission preservation and
//! symlink-escape filtering.

use std::path::{Path, PathBuf};

use escape_config::WorkspaceManifest;

use super::paths::copy_excluded;
use super::plan::is_database_path;

pub(super) fn copy_file(
    source: &Path,
    destination: &Path,
    meta: &std::fs::Metadata,
) -> Result<(), String> {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create `{}`: {error}", parent.display()))?;
    }
    std::fs::copy(source, destination).map_err(|error| {
        format!(
            "cannot copy `{}` -> `{}`: {error}",
            source.display(),
            destination.display()
        )
    })?;
    std::fs::set_permissions(destination, meta.permissions()).map_err(|error| {
        format!(
            "cannot preserve permissions on `{}`: {error}",
            destination.display()
        )
    })?;
    Ok(())
}

/// Recursively copies `source` to `destination` with deploy exclusions:
/// repo copies skip `.git`, `target`, live/protected paths and database
/// sidecars; artifact copies skip database sidecars. Symlinks are recreated
/// only when relative and resolving inside the source root.
#[allow(clippy::too_many_lines)]
pub(super) fn copy_tree(
    source: &Path,
    destination: &Path,
    manifest: Option<&WorkspaceManifest>,
    policy_root: &Path,
) -> Result<(), String> {
    let canonical_policy =
        std::fs::canonicalize(policy_root).unwrap_or_else(|_| policy_root.to_path_buf());
    copy_dir_contents(source, destination, manifest, &canonical_policy)?;
    if let Ok(meta) = std::fs::metadata(source)
        && let Err(error) = std::fs::set_permissions(destination, meta.permissions())
    {
        return Err(format!(
            "cannot preserve permissions on `{}`: {error}",
            destination.display()
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn copy_dir_contents(
    source: &Path,
    destination: &Path,
    manifest: Option<&WorkspaceManifest>,
    canonical_policy: &Path,
) -> Result<(), String> {
    std::fs::create_dir_all(destination)
        .map_err(|error| format!("cannot create `{}`: {error}", destination.display()))?;
    let mut children: Vec<PathBuf> = std::fs::read_dir(source)
        .map_err(|error| format!("cannot read `{}`: {error}", source.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for child in children {
        let Some(name) = child.file_name() else {
            continue;
        };
        let target = destination.join(name);
        if excluded(&child, manifest) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&child)
            .map_err(|error| format!("cannot inspect `{}`: {error}", child.display()))?;
        if meta.file_type().is_symlink() {
            copy_symlink(&child, &target, manifest, canonical_policy)?;
        } else if meta.is_dir() {
            copy_dir_contents(&child, &target, manifest, canonical_policy)?;
            let _ = std::fs::set_permissions(&target, meta.permissions());
        } else if meta.is_file() {
            copy_file(&child, &target, &meta)?;
        }
    }
    Ok(())
}

fn excluded(path: &Path, manifest: Option<&WorkspaceManifest>) -> bool {
    match manifest {
        Some(manifest) => copy_excluded(manifest, path),
        None => is_database_path(path),
    }
}

#[cfg(unix)]
fn copy_symlink(
    source: &Path,
    destination: &Path,
    manifest: Option<&WorkspaceManifest>,
    canonical_policy: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::symlink;
    let Ok(target) = std::fs::read_link(source) else {
        return Ok(());
    };
    if target.is_absolute() {
        return Ok(());
    }
    let Ok(canonical) = std::fs::canonicalize(source) else {
        return Ok(());
    };
    if !canonical.starts_with(canonical_policy) || excluded(&canonical, manifest) {
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create `{}`: {error}", parent.display()))?;
    }
    symlink(&target, destination).map_err(|error| {
        format!(
            "cannot recreate symlink `{}`: {error}",
            destination.display()
        )
    })?;
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // mirrors the Unix signature; symlinks are skipped on other platforms
fn copy_symlink(
    _source: &Path,
    _destination: &Path,
    _manifest: Option<&WorkspaceManifest>,
    _canonical_policy: &Path,
) -> Result<(), String> {
    Ok(())
}
