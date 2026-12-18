//! Durable context boxes (`docs/25-context-boxes.md`).
//!
//! Boxes are the stable substrate a compaction summary points at instead of
//! restating. They are addressed by `key` inside one session tree (`root_id`),
//! carry a `stable` or `temporary` lifetime, and are read on demand: the prompt
//! only ever renders the index.

mod lifecycle;
mod meta;
mod query;
mod read;
mod resolve;
mod types;
mod write;

pub use types::{BoxMetaPatch, BoxPage, BoxQuery, BoxSearchQuery, EditBox, NewBox, WriteBox};

/// Accepted lifetimes. `stable` survives compactions, `temporary` expires on
/// each successful one.
pub const BOX_KINDS: [&str; 2] = ["stable", "temporary"];

/// Accepted visibility scopes for context boxes.
/// `tree` boxes are shared across all sessions under `root_id`;
/// `session` boxes are private to `owner_session`;
/// `project` boxes persist across sessions within one `project_id`.
pub const BOX_SCOPES: [&str; 3] = ["tree", "session", "project"];

/// Hard content cap accepted by the store. A box above this cannot be loaded
/// in a bounded number of reads, so the write fails instead of truncating.
pub const MAX_BOX_CHARS: usize = 262_144;

/// Keys are addressable identifiers: lowercase letters, digits, `.`, `_`, `-`.
pub const MAX_BOX_KEY_CHARS: usize = 64;

pub(super) const LIST_DEFAULT: usize = 100;
pub(super) const LIST_CAP: usize = 200;
pub(super) const SEARCH_DEFAULT: usize = 20;
pub(super) const SEARCH_CAP: usize = 50;

/// Owner ids bound into one `IN (...)` list. SQLite's default host-parameter
/// limit is 999; 500 leaves headroom for the fixed parameters and keeps the
/// statement small.
pub(super) const OWNER_CHUNK: usize = 500;

pub(crate) const BOX_COLUMNS: &str = "id, project_id, root_id, owner_session, scope, key, title, \
description, kind, tags, content, revision, time_created, time_updated, time_expired";

#[cfg(test)]
mod tests {
    use super::resolve::validate_key;
    use super::*;

    #[test]
    fn keys_are_restricted_to_addressable_characters() {
        assert!(validate_key("decisions").is_ok());
        assert!(validate_key("a.b_c-d1").is_ok());
        assert!(validate_key("").is_err());
        assert!(validate_key("Upper").is_err());
        assert!(validate_key("with space").is_err());
        assert!(validate_key(&"a".repeat(MAX_BOX_KEY_CHARS + 1)).is_err());
    }
}
