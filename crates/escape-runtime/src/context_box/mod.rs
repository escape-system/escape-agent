//! Context box tools and the `oc/boxes` prompt index (`docs/25-context-boxes.md`).
//!
//! Boxes are addressed by key inside one session tree. The model sees a
//! compact index in the system prefix and loads content on demand with
//! `box_read`; nothing but the index is ever inlined. Writes are
//! create-or-update, so a retry never duplicates a box.
//!
//! `compact_context` never compacts inside a tool call: it enqueues a
//! `compaction` inbox row and wakes the actor, which runs it at the next
//! boundary. That keeps the current turn's transcript intact while the request
//! is made.

mod compact;
mod delete;
mod edit;
mod list;
mod meta;
mod parse;
mod read;
mod render;
mod scope;
mod search;
mod tools;
mod write;

#[cfg(test)]
mod tests;

pub use render::{render_box_index, render_project_box_index};
pub use tools::BoxTools;

/// Maximum characters accepted by one `box_write` call. The store's hard cap
/// is higher so an append can grow a box across several calls.
pub const MAX_BOX_WRITE_CHARS: usize = 60_000;

/// Characters returned by one `box_read` call.
pub const BOX_READ_CHUNK: usize = 20_000;

/// Boxes rendered in the prompt index. Index queries fetch one row past this
/// limit so the renderer can prove that more boxes exist (the store caps one
/// page at 200 rows, so the extra row is always available).
pub const BOX_INDEX_MAX: usize = 100;

/// Rows the index query fetches: one past [`BOX_INDEX_MAX`] so the renderer can
/// prove that more boxes exist instead of truncating silently. The store clamps
/// one page at 200 rows, so the probe row is always available.
pub(crate) const BOX_INDEX_QUERY_MAX: usize = BOX_INDEX_MAX + 1;
