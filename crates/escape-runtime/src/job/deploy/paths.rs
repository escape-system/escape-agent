//! Deploy path normalization, database exclusions and repo copy filters.

use std::path::{Component, Path, PathBuf};

use escape_config::WorkspaceManifest;

use crate::capability::WorkspaceManifestPolicy;

/// True when any path component names a SQLite/SQL database or sidecar.
#[must_use]
pub fn is_database_path(path: &Path) -> bool {
    const SUFFIXES: [&str; 6] = [
        ".db",
        ".db-wal",
        ".db-shm",
        ".sqlite",
        ".sqlite-wal",
        ".sqlite-shm",
    ];
    path.components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
    })
}

/// Lexical absolute path normalization without following symlinks.
#[must_use]
pub(crate) fn normalize_abs(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Copy-filter helper: true when a repo path must not enter staging.
#[must_use]
pub(crate) fn copy_excluded(manifest: &WorkspaceManifest, path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.contains("/.escape-agent/deploy-staging")
        || path.ends_with(".escape-agent/deploy-staging")
    {
        return true;
    }
    if path.components().any(|component| {
        let name = component.as_os_str();
        name == ".git" || name == "target"
    }) {
        return true;
    }
    if is_database_path(path) {
        return true;
    }
    if let Some(target_dir) = manifest.budgets.target_dir.as_deref() {
        let resolved = manifest.resolve_workspace_path(target_dir);
        if path == resolved || path.starts_with(&resolved) {
            return true;
        }
    }
    let policy = WorkspaceManifestPolicy::from_manifest(manifest);
    policy.matches_protected_path(&manifest.root.to_string_lossy(), &path.to_string_lossy())
}

/// Resolves a recipe `cwd` relative to `base`, rejecting escapes.
pub(crate) fn recipe_cwd(base: &Path, cwd: Option<&str>) -> Result<PathBuf, String> {
    let Some(raw) = cwd.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(base.to_path_buf());
    };
    let candidate = Path::new(raw);
    let resolved = if candidate.is_absolute() {
        normalize_abs(candidate)
    } else {
        normalize_abs(&base.join(candidate))
    };
    if resolved != base && !resolved.starts_with(base) {
        return Err(format!(
            "recipe cwd `{raw}` escapes base directory `{}`",
            base.display()
        ));
    }
    Ok(resolved)
}
