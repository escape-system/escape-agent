use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use escape_runtime::{PermissionAsk, PermissionDecision};
use escape_store::{NewInbox, Store, StoreError};
use escape_types::permission::{
    PermissionReply, PermissionRequest, PermissionSource, PermissionSourceKind,
};
use escape_types::{
    ApiError, Durable, EventEnvelope, EventId, EventLocation, EventPayload, InboxItem, MessageId,
    PermissionRequestId, SessionId, SessionInboxEnqueued, now_millis,
};
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};

use super::rules::{durable_rules, persist};
use super::{DECLINED, PendingGuard, RestoredPermissionNote, not_found};

/// One unresolved question.
pub(super) struct Pending {
    pub(super) id: String,
    pub(super) session_id: String,
    pub(super) action: String,
    pub(super) resources: Vec<String>,
    pub(super) request: Value,
    pub(super) sender: Option<oneshot::Sender<PermissionDecision>>,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pending")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

/// Session-scoped mirror of an `always` reply, used when no durable rule could
/// be written.
#[derive(Debug, Clone)]
struct SavedRule {
    session_id: String,
    action: String,
    resources: Vec<String>,
}

/// Rule view used by coverage checks: one action plus the resources it covers.
/// A `*` resource covers every resource of the same action.
#[derive(Debug, Clone)]
pub(super) struct Rule {
    pub(super) action: String,
    pub(super) resources: Vec<String>,
    /// Whether this rule came from `permission_saved` (survives a restart) or
    /// only from the in-memory mirror. Used to report `permission.replied
    /// .durable` for requests auto-resolved by it.
    pub(super) durable: bool,
}

/// Whether `rules` cover every `resource` of `action`.
///
/// Saved rules use the same `*`/`?` glob matching as config and session rules
/// (case-insensitive on Windows, `/`-normalized), so a `*.env` or `*` rule
/// really covers the ask instead of only matching a literal string.
pub(super) fn covered(rules: &[Rule], action: &str, resources: &[String]) -> bool {
    if resources.is_empty() {
        // Fail closed: an ask with no known resource must never be auto-allowed
        // by vacuous coverage (even with zero saved rules).
        return false;
    }
    resources.iter().all(|resource| {
        rules.iter().any(|rule| {
            escape_config::wildcard_match(action, &rule.action)
                && rule
                    .resources
                    .iter()
                    .any(|saved| escape_config::wildcard_match(resource, saved))
        })
    })
}

/// Like [`covered`], but every matching rule must be a durable one. A sibling
/// that needs the in-memory mirror to be allowed is not durable.
fn covered_durably(rules: &[Rule], action: &str, resources: &[String]) -> bool {
    resources.iter().all(|resource| {
        rules.iter().any(|rule| {
            rule.durable
                && escape_config::wildcard_match(action, &rule.action)
                && rule
                    .resources
                    .iter()
                    .any(|saved| escape_config::wildcard_match(resource, saved))
        })
    })
}

/// `permission.replied` payload.
///
/// `durable` says whether the reply's effect survives a restart: reject/once
/// replies have nothing to persist, and an `always` reply is only `durable`
/// when every saved-rule write committed. See the module doc.
fn replied(entry: &Pending, reply: PermissionReply, durable: bool) -> Value {
    json!({
        "sessionID": entry.session_id,
        "requestID": entry.id,
        "reply": reply,
        "durable": durable,
    })
}

/// In-flight `always` rule registered immediately before awaiting durable
/// persistence so a concurrent `ask()` never double-prompts.
#[derive(Debug, Clone)]
struct InFlightRule {
    token: u64,
    session_id: String,
    action: String,
    resources: Vec<String>,
}

#[derive(Debug, Default)]
struct SavedState {
    /// In-memory mirror of `always` answers whose durable write failed.
    mirror: Vec<SavedRule>,
    /// Rules currently being persisted to SQLite.
    in_flight: Vec<InFlightRule>,
}

/// Deferred durable work for an `always` reply so callers can either await it
/// synchronously (`reply_async`) or spawn it (`reply`).
pub(super) struct AlwaysWork {
    entry: Pending,
    token: u64,
    store: Arc<Store>,
}

#[derive(Debug, Default)]
pub(super) struct State {
    pub(super) pending: Mutex<Vec<Pending>>,
    /// In-memory mirror of failed `always` answers plus currently persisting
    /// `always` rules. Never populated with rules that already committed.
    saved: Mutex<SavedState>,
    next_in_flight: AtomicU64,
    /// `(session_id, request_id)` pairs captured by the most recent
    /// `snapshot_pending()` call so `clear_for_update()` can detect and reject
    /// asks that arrived after the snapshot.
    snapshotted_for_update: Mutex<Option<HashSet<(String, String)>>>,
}
