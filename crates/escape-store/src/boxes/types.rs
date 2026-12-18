use serde_json::Value;

/// A box to create or update in the shared tree scope. Create-or-update is
/// keyed by `(root_id, scope='tree', key)`: an existing box is rewritten and
/// its `revision` bumped, so a retried write never creates a duplicate. A
/// soft-deleted row is recreated in place with a fresh revision history.
#[derive(Debug, Clone)]
pub struct NewBox {
    /// Owning session tree root (`ses_…`).
    pub root_id: String,
    /// Session that writes the row (the caller, not the root).
    pub owner_session: String,
    /// Stable address inside the tree.
    pub key: String,
    /// Display title; falls back to the key in the index.
    pub title: Option<String>,
    /// One-line description rendered in the index.
    pub description: Option<String>,
    /// `stable` or `temporary`.
    pub kind: String,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// Full content after any append.
    pub content: String,
}

/// Scoped box write with optional preservation of existing `kind`/`tags` on
/// update or append, plus optional optimistic concurrency (`expected_revision`).
#[derive(Debug, Clone, Default)]
pub struct WriteBox {
    /// Owning project id (`prj_…`), required when `scope = "project"` unless
    /// resolved from `root_id`.
    pub project_id: Option<String>,
    /// Owning session tree root (`ses_…`), required for `tree` / `session`.
    pub root_id: String,
    /// Session that writes the row (and owns `session`-scoped rows).
    pub owner_session: String,
    /// `tree` (default), `session`, or `project`.
    pub scope: Option<String>,
    /// Box key (`[a-z0-9._-]{1,64}`).
    pub key: String,
    /// Display title; keeps existing value on live update when omitted,
    /// cleared when recreating a deleted key.
    pub title: Option<String>,
    /// One-line description rendered in the index (required for `project` boxes).
    pub description: Option<String>,
    /// `stable` or `temporary`. On live updates/appends, `None` preserves the
    /// existing box kind; on new creates it defaults to `stable`. `project`
    /// boxes must be `stable`.
    pub kind: Option<String>,
    /// Free-form tags. On live updates/appends, `None` preserves existing tags.
    pub tags: Option<Vec<String>>,
    /// Content to write or append.
    pub content: String,
    /// Optional optimistic lock: fails if live revision != expected.
    pub expected_revision: Option<i64>,
}

/// Targeted find-and-replace inside an existing live, unexpired box.
#[derive(Debug, Clone, Default)]
pub struct EditBox {
    /// Owning project id (`prj_…`) when targeting or resolving `project` scope.
    pub project_id: Option<String>,
    /// Owning session tree root.
    pub root_id: String,
    /// Session performing the edit.
    pub owner_session: String,
    /// Explicit `tree` / `session` / `project`, or `None` for caller `session` -> `tree` -> `project`.
    pub scope: Option<String>,
    /// Box key.
    pub key: String,
    /// Exact non-empty text to match.
    pub find: String,
    /// Replacement text.
    pub replace: String,
    /// Replace every match instead of requiring a unique match.
    pub replace_all: bool,
    /// Optional optimistic lock against current revision.
    pub expected_revision: Option<i64>,
}

/// Metadata/lifecycle/scope update without rewriting box content.
#[derive(Debug, Clone, Default)]
pub struct BoxMetaPatch {
    /// Owning project id (`prj_…`) when targeting or promoting to `project` scope.
    pub project_id: Option<String>,
    /// Owning session tree root.
    pub root_id: String,
    /// Calling session id.
    pub owner_session: String,
    /// Current scope filter (`tree`/`session`/`project`) or `None` for precedence lookup.
    pub scope: Option<String>,
    /// Current box key.
    pub key: String,
    /// Optional renamed key.
    pub new_key: Option<String>,
    /// Optional target scope (`tree` <-> `session` <-> `project`).
    pub new_scope: Option<String>,
    /// Optional target kind (`stable` <-> `temporary`).
    pub kind: Option<String>,
    /// Optional new title.
    pub title: Option<String>,
    /// Optional new description.
    pub description: Option<String>,
    /// Optional replacement tags.
    pub tags: Option<Vec<String>>,
    /// Clear `time_expired` without rewriting content.
    pub revive: bool,
    /// Optional optimistic lock.
    pub expected_revision: Option<i64>,
}

/// Filters for [`crate::Store::list_boxes`].
#[derive(Debug, Clone, Default)]
pub struct BoxQuery {
    /// Project id used when querying `project` scope or combining visible scopes.
    pub project_id: Option<String>,
    /// Session tree root.
    pub root_id: String,
    /// Restrict to one scope (`tree`/`session`/`project`).
    pub scope: Option<String>,
    /// When set, `session` boxes belong only to this `owner_session`.
    pub session_id: Option<String>,
    /// Restrict to one kind (`stable`/`temporary`).
    pub kind: Option<String>,
    /// Key prefix filter.
    pub prefix: Option<String>,
    /// Exact tag filter.
    pub tag: Option<String>,
    /// Pagination cursor returned by a previous `BoxPage::next_cursor`.
    pub cursor: Option<String>,
    /// Include `temporary` boxes already expired by a compaction.
    pub include_expired: bool,
    /// Page size; `0` uses the default (100) and values above 200 are clamped.
    pub limit: usize,
}

/// Filters for [`crate::Store::search_boxes`].
#[derive(Debug, Clone, Default)]
pub struct BoxSearchQuery {
    /// Project id used when searching `project` scope or combining visible scopes.
    pub project_id: Option<String>,
    /// Session tree root.
    pub root_id: String,
    /// Restrict to one scope (`tree`/`session`/`project`).
    pub scope: Option<String>,
    /// Caller session id (isolates `session` scope boxes).
    pub session_id: Option<String>,
    /// Restrict to one kind (`stable`/`temporary`).
    pub kind: Option<String>,
    /// Key prefix filter.
    pub prefix: Option<String>,
    /// Exact tag filter.
    pub tag: Option<String>,
    /// Include expired temporary boxes.
    pub include_expired: bool,
    /// Case-insensitive substring query.
    pub query: String,
    /// Maximum hits (default 20, cap 50).
    pub limit: usize,
}

/// One page of box rows plus whether more remain.
#[derive(Debug, Clone)]
pub struct BoxPage {
    /// Wire box rows ordered by `key`.
    pub items: Vec<Value>,
    /// True when the limit cut the result set.
    pub has_more: bool,
    /// Opaque pagination cursor when `has_more` is true.
    pub next_cursor: Option<String>,
}
