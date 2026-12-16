//! Filesystem routes: read one file, list one directory, find recursively.
//!
//! Reads and finds resolve their path against the request location and must
//! canonicalize *inside* that location. Parent components (`..`) are rejected
//! outright; symlinks that point outside the location fail the prefix check.
//! Violations answer the same `404 FileNotFoundError` as a missing file so the
//! route never reveals what exists outside the location. Directory *listing*
//! is the one exception: the web picker walks from the location to parents and
//! other drives, so `fs/list` resolves absolute or relative paths without
//! confinement and answers 404 only when the directory does not exist.
//!
//! `GET /api/fs/read/*` is the only route that returns raw bytes. It carries a
//! strong `sha256` `ETag` (`"<64 hex chars>"`), `Last-Modified`, `Accept-Ranges`
//! and single-range `206` support; multiple or malformed ranges fall back to the
//! full `200` response.
//!
//! Only regular files are readable: directories answer `400 IsDirectoryError`,
//! devices, FIFOs and sockets answer the same `404 FileNotFoundError` as a
//! missing file, so a blocking or endless source is never opened. The read is
//! streamed through a `MAX_READ_BYTES + 1` cap, and a file that grows past the
//! cap after the metadata check answers `413 RequestTooLargeError`.

mod entries;
mod errors;
mod find;
mod list;
mod paths;
mod read;
mod types;

pub(crate) use errors::{file_not_found, internal};
// Kept at the original module path even though callers only use it inside `paths`.
#[allow(unused_imports)]
pub(crate) use errors::location_not_found;
pub use find::{FindQuery, find};
pub use list::{ListQuery, list};
pub(crate) use paths::{canonical_root, confined, confined_target, display_path};
pub use read::read;
pub use types::{FsEntry, FsEntryKind};
