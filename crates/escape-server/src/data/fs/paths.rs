//! Path resolution and confinement helpers shared by the filesystem routes.

use std::path::{Component, Path, PathBuf};

use escape_types::ApiError;

use crate::data::location;
use crate::error::ErrorResponse;

use super::errors::{file_not_found, location_not_found};

/// Absolute path without Windows' `\\?\` verbatim prefix.
pub(crate) fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    }
}

/// Canonical location root; a missing location is the documented 404.
pub(crate) fn canonical_root(
    resolved: &location::RequestLocation,
) -> Result<PathBuf, ErrorResponse> {
    std::fs::canonicalize(&resolved.directory)
        .map_err(|_| ErrorResponse::from(location_not_found(&resolved.reference())))
}

/// Resolve `raw` for directory navigation.
///
/// Listing may leave the location: an absolute path is used as-is, a relative
/// one is joined to `root`, and `..` components are allowed. The canonical
/// result must exist and be a directory; anything else is the same 404 as a
/// missing directory. Only `fs/list` uses this; reads and finds stay confined.
pub(super) fn navigate(root: &Path, raw: &str) -> Result<PathBuf, ErrorResponse> {
    let requested = Path::new(raw);
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };
    let absolute = std::path::absolute(&joined).unwrap_or(joined);
    let canonical =
        std::fs::canonicalize(&absolute).map_err(|_| ErrorResponse::from(file_not_found(raw)))?;
    let meta =
        std::fs::metadata(&canonical).map_err(|_| ErrorResponse::from(file_not_found(raw)))?;
    if !meta.is_dir() {
        return Err(ErrorResponse::from(file_not_found(raw)));
    }
    Ok(canonical)
}

/// Resolve `raw` against `root` and require the canonical result to stay inside.
pub(crate) fn confined(root: &Path, raw: &str) -> Result<PathBuf, ErrorResponse> {
    let requested = Path::new(raw);
    if requested
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(ErrorResponse::from(file_not_found(raw)));
    }
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };
    let canonical =
        std::fs::canonicalize(&joined).map_err(|_| ErrorResponse::from(file_not_found(raw)))?;
    if !canonical.starts_with(root) {
        return Err(ErrorResponse::from(file_not_found(raw)));
    }
    Ok(canonical)
}

/// Resolve `raw` against `root` for a write, allowing the final component (and
/// any missing parents) to not exist yet.
///
/// The nearest existing ancestor must canonicalize inside `root`; an existing
/// target is canonicalized too, so a symlink pointing outside is rejected. The
/// caller must re-check the canonical parent after creating directories.
pub(crate) fn confined_target(root: &Path, raw: &str) -> Result<PathBuf, ErrorResponse> {
    if raw.trim().is_empty() {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "BadRequestError",
            "A file path is required",
        )));
    }
    let requested = Path::new(raw);
    if requested
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(ErrorResponse::from(file_not_found(raw)));
    }
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };

    let mut ancestor = joined.as_path();
    let mut remainder = PathBuf::new();
    while !ancestor.exists() {
        let Some(parent) = ancestor.parent() else {
            return Err(ErrorResponse::from(file_not_found(raw)));
        };
        let Some(name) = ancestor.file_name() else {
            return Err(ErrorResponse::from(file_not_found(raw)));
        };
        let mut next = PathBuf::from(name);
        if !remainder.as_os_str().is_empty() {
            next.push(&remainder);
        }
        remainder = next;
        ancestor = parent;
    }

    let canonical_ancestor =
        std::fs::canonicalize(ancestor).map_err(|_| ErrorResponse::from(file_not_found(raw)))?;
    if !canonical_ancestor.starts_with(root) {
        return Err(ErrorResponse::from(file_not_found(raw)));
    }
    let target = if remainder.as_os_str().is_empty() {
        canonical_ancestor
    } else {
        canonical_ancestor.join(remainder)
    };
    if target.as_path() == root || target.file_name().is_none() {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "BadRequestError",
            "A file path is required",
        )));
    }
    if target.exists() {
        let canonical =
            std::fs::canonicalize(&target).map_err(|_| ErrorResponse::from(file_not_found(raw)))?;
        if !canonical.starts_with(root) {
            return Err(ErrorResponse::from(file_not_found(raw)));
        }
        return Ok(canonical);
    }
    Ok(target)
}
