//! Wire entry types shared by the list and find routes.

use serde::Serialize;

/// One `FileSystem.Entry` as served by this server.
///
/// Upstream's entry is only `{path,type}` and requires `path` to be relative
/// to the requested location; the client also needs name, size and mtime to
/// render a file tree without a second round trip, so those are additive.
/// `path` stays relative to the requested location root (also when listing a
/// nested directory or a picker directory outside the location), while
/// `absolute` carries the resolved filesystem path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FsEntry {
    pub name: String,
    pub path: String,
    pub absolute: String,
    #[serde(rename = "type")]
    pub kind: FsEntryKind,
    pub size: u64,
    /// Epoch milliseconds, `0` when the platform has no mtime.
    pub modified: i64,
}

/// `FileSystem.Entry.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FsEntryKind {
    File,
    Directory,
}
