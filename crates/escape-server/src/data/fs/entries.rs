//! Directory entry construction shared by list and find.

use std::path::Path;
use std::time::UNIX_EPOCH;

use super::paths::display_path;
use super::types::{FsEntry, FsEntryKind};

/// Whether an entry is one of the kinds this API models. Devices, FIFOs and
/// sockets are skipped rather than being misreported as files.
pub(super) fn is_listable(meta: &std::fs::Metadata) -> bool {
    let kind = meta.file_type();
    kind.is_file() || kind.is_dir() || kind.is_symlink()
}

/// Build one entry relative to the requested location root.
///
/// Symlinks are normalized to the kind of their resolved target because the
/// client union is only `file | directory`; an entry whose link target is
/// missing (or otherwise unreadable) is skipped instead of being misreported.
pub(super) fn entry_for(
    root: &Path,
    name: String,
    path: &Path,
    meta: &std::fs::Metadata,
) -> Option<FsEntry> {
    let (kind, size) = if meta.file_type().is_symlink() {
        // `fs::metadata` follows the link; a broken link or a target outside
        // the file/directory union is skipped rather than guessed.
        let target = std::fs::metadata(path).ok()?;
        if target.is_dir() {
            (FsEntryKind::Directory, 0)
        } else if target.is_file() {
            (FsEntryKind::File, target.len())
        } else {
            return None;
        }
    } else if meta.is_dir() {
        (FsEntryKind::Directory, 0)
    } else {
        (FsEntryKind::File, meta.len())
    };
    Some(FsEntry {
        name,
        path: relative(root, path),
        absolute: display_path(path),
        kind,
        size,
        modified: modified_millis(meta),
    })
}

/// Entry path relative to the requested location root, `/`-separated.
///
/// A listing may target a picker directory outside the location; there is no
/// relative form then, so the absolute path is the fallback (the same text
/// `absolute` carries).
pub(super) fn relative(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(relative) => relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => display_path(path),
    }
}

fn modified_millis(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}
