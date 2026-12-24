//! Permission broker: the server half of the runtime's `Ask` flow.
//!
//! The runtime hands each `ask` rule to [`PermissionBroker::resolve`]. The
//! broker publishes `permission.asked` and waits for the UI to POST a reply.
//! There is deliberately no timeout: an unanswered request waits until the
//! client replies, the execution is interrupted, or the server shuts down.
//!
//! # Saved rules
//!
//! `always` persists every resource of the answered request to the
//! `permission_saved` table for the project owning the session
//! ([`Store::save_permission_rule`]). The write runs on a spawned task and
//! `permission.replied` is published only after it committed, so receiving that
//! event implies the rule is durable. Pending requests of the same session that
//! the new rules fully cover are then allowed without a second reply and
//! published with `reply: "always"` (docs/14: "auto-resolving now-allowed
//! ones"); uncovered requests stay pending.
//!
//! Lookups go through the same table, scoped to the session's project, so a
//! rule saved in one session auto-allows asks in every other session of that
//! project and survives a restart. The in-memory mirror is only populated when
//! a durable rule could not be written (deleting a `psv_` row therefore always
//! takes effect): a broker without a store ([`PermissionBroker::new`], used by
//! tests and embedders) keeps saved rules in memory keyed by session for the
//! broker's lifetime only, and the same fallback applies when a durable write
//! cannot run.

use std::sync::Arc;

use escape_runtime::{PermissionAsk, PermissionDecision, PermissionHandler};
use escape_store::Store;
use escape_types::permission::PermissionReply;
use escape_types::{ApiError, EventEnvelope};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};

use state::{Pending, State, covered, enqueue_and_publish_restored_notes};

mod rules;
mod state;

/// Synthetic inbox notification emitted for a permission prompt that was
/// restored across a self-update restart and had no live `oneshot` waiter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoredPermissionNote {
    pub session_id: String,
    pub message_id: String,
    pub request_id: String,
    pub reply: String,
    pub text: String,
}

impl RestoredPermissionNote {
    /// Wire inbox payload for this synthetic note.
    #[must_use]
    pub fn payload(&self) -> Value {
        json!({
            "text": self.text,
            "metadata": {
                "source": "permission_resume",
                "requestID": self.request_id,
                "reply": self.reply,
            }
        })
    }
}

/// Message carried by a `Deny` when the host tears the request down.
const DECLINED: &str = "Permission request was declined because the server is shutting down.";

/// Shared broker handle. Cloning is cheap; dropping the last handle rejects
/// every pending request with a deny.
#[derive(Debug, Clone)]
pub struct PermissionBroker {
    inner: Arc<Inner>,
}

struct Inner {
    tx: broadcast::Sender<Arc<EventEnvelope>>,
    store: Option<Arc<Store>>,
    state: Arc<State>,
}

/// Removes a pending request when its resolver future is dropped, which is how
/// an interrupted execution abandons an unanswered question.
struct PendingGuard {
    state: Arc<State>,
    tx: broadcast::Sender<Arc<EventEnvelope>>,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.state.remove_and_publish_cancelled(&self.tx, &self.id);
    }
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PermissionBroker")
            .field("pending", &self.state.pending.lock().map_or(0, |p| p.len()))
            .finish_non_exhaustive()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.state.reject_all(&self.tx, DECLINED);
    }
}

impl PermissionBroker {
    /// Broker without a store: `always` rules apply to their session from an
    /// in-memory mirror for the lifetime of the broker and are lost on restart.
    #[must_use]
    pub fn new(tx: broadcast::Sender<Arc<EventEnvelope>>) -> Self {
        Self::build(tx, None)
    }

    /// Broker that persists `always` rules to `permission_saved`.
    #[must_use]
    pub fn with_store(tx: broadcast::Sender<Arc<EventEnvelope>>, store: Arc<Store>) -> Self {
        Self::build(tx, Some(store))
    }

    /// Build a broker that publishes on an existing server state's bus and
    /// persists `always` rules through its store.
    #[must_use]
    pub fn from_state(state: &crate::AppState) -> Self {
        Self::build(state.bus().clone(), state.store().cloned())
    }

    fn build(tx: broadcast::Sender<Arc<EventEnvelope>>, store: Option<Arc<Store>>) -> Self {
        Self {
            inner: Arc::new(Inner {
                tx,
                store,
                state: Arc::new(State::default()),
            }),
        }
    }

    /// Pending requests for one session, in arrival order.
    #[must_use]
    pub fn pending(&self, session_id: &str) -> Vec<Value> {
        self.inner.state.pending(session_id)
    }

    /// Whether the saved rules that apply to `session_id` cover every
    /// `resource` of `action`. Used by the admission route so a rule saved by
    /// `always` also answers a direct `POST .../permission` instead of parking
    /// a request nobody awaits.
    pub async fn covers_saved(&self, session_id: &str, action: &str, resources: &[String]) -> bool {
        let rules = self
            .inner
            .state
            .rules(self.inner.store.as_deref(), session_id)
            .await;
        covered(&rules, action, resources)
    }

    /// One pending request, or `None` after it was answered.
    #[must_use]
    pub fn request(&self, session_id: &str, request_id: &str) -> Option<Value> {
        self.inner.state.request(session_id, request_id)
    }

    /// Register a request created by `POST .../permission` rather than by a
    /// running tool. Nothing awaits the decision; a reply simply clears it.
    ///
    /// Deduplicated by `(session_id, id)`, matching [`Self::restore_pending`].
    pub fn enqueue(
        &self,
        session_id: &str,
        id: &str,
        action: String,
        resources: Vec<String>,
        request: Value,
    ) {
        let (sender, _receiver) = oneshot::channel();
        {
            let mut pending = self.inner.state.pending.lock().expect("permission pending");
            if pending
                .iter()
                .any(|entry| entry.session_id == session_id && entry.id == id)
            {
                return;
            }
            pending.push(Pending {
                id: id.to_owned(),
                session_id: session_id.to_owned(),
                action,
                resources,
                request: request.clone(),
                sender: Some(sender),
            });
            State::publish(&self.inner.tx, "permission.asked", request);
        }
    }

    /// Resolve one request synchronously. Returns `PermissionNotFoundError`
    /// when it is not pending for this session.
    ///
    /// `always` registers the rule in-flight immediately so a follow-up `ask()`
    /// never double-prompts, persists on a spawned task, and publishes
    /// `permission.replied` after commit. HTTP callers should prefer
    /// [`Self::reply_async`] so persistence and restored permission notes
    /// settle before responding.
    pub fn reply(
        &self,
        session_id: &str,
        request_id: &str,
        reply: PermissionReply,
        message: Option<String>,
    ) -> Result<(), ApiError> {
        let (mut notes, always_work) = self.inner.state.reply_parts(
            &self.inner.tx,
            self.inner.store.as_ref(),
            session_id,
            request_id,
            reply,
            message,
        )?;
        match (always_work, tokio::runtime::Handle::try_current()) {
            (Some(work), Ok(handle)) => {
                let state = Arc::clone(&self.inner.state);
                let tx = self.inner.tx.clone();
                let store = self.inner.store.clone();
                handle.spawn(async move {
                    notes.extend(state.finish_always(&tx, work).await);
                    if !notes.is_empty()
                        && let Some(store) = store
                    {
                        enqueue_and_publish_restored_notes(tx, store, notes).await;
                    }
                });
            }
            (Some(work), Err(_)) => {
                notes.extend(
                    self.inner
                        .state
                        .fallback_always_no_runtime(&self.inner.tx, &work),
                );
                if !notes.is_empty() {
                    tracing::warn!(
                        count = notes.len(),
                        "no tokio runtime to enqueue restored permission reply notes"
                    );
                }
            }
            (None, Ok(handle)) if !notes.is_empty() => {
                if let Some(store) = self.inner.store.clone() {
                    let tx = self.inner.tx.clone();
                    handle.spawn(enqueue_and_publish_restored_notes(tx, store, notes));
                }
            }
            (None, Err(_)) if !notes.is_empty() => {
                tracing::warn!(
                    count = notes.len(),
                    "no tokio runtime to enqueue restored permission reply notes"
                );
            }
            (None, _) => {}
        }
        Ok(())
    }

    /// Resolve one request and await `always` persistence plus sibling
    /// auto-resolution, returning synthetic inbox notes for every restored
    /// prompt (direct or drained sibling) that had no live `oneshot` waiter.
    pub async fn reply_async(
        &self,
        session_id: &str,
        request_id: &str,
        reply: PermissionReply,
        message: Option<String>,
    ) -> Result<Vec<RestoredPermissionNote>, ApiError> {
        let (mut notes, always_work) = self.inner.state.reply_parts(
            &self.inner.tx,
            self.inner.store.as_ref(),
            session_id,
            request_id,
            reply,
            message,
        )?;
        if let Some(work) = always_work {
            notes.extend(self.inner.state.finish_always(&self.inner.tx, work).await);
        }
        Ok(notes)
    }

    /// Reject every pending request; used by shutdown paths that cannot wait
    /// for the last handle to drop.
    pub fn reject_all(&self, message: &str) {
        self.inner.state.reject_all(&self.inner.tx, message);
    }

    /// Snapshot all currently unanswered permission asks so a planned
    /// self-update restart can restore them verbatim without denying them.
    #[must_use]
    pub fn snapshot_pending(&self) -> Vec<PendingPermissionSnapshot> {
        self.inner.state.snapshot_pending()
    }

    /// Restore previously snapshotted permission asks and re-publish
    /// `permission.asked` events after an update restart.
    #[must_use]
    pub fn restore_pending(&self, items: Vec<PendingPermissionSnapshot>) -> usize {
        self.inner.state.restore_pending(&self.inner.tx, items)
    }

    /// Release snapshotted pending entries silently during a planned
    /// self-update restart after [`Self::snapshot_pending`] has durably
    /// persisted them; reject and log any asks created after the snapshot.
    pub fn clear_for_update(&self) {
        self.inner.state.clear_for_update(&self.inner.tx);
    }

    /// Whether `(session_id, request_id)` was restored across a self-update
    /// restart without a live in-memory `oneshot` waiter.
    #[must_use]
    pub fn is_restored(&self, session_id: &str, request_id: &str) -> bool {
        self.inner.state.is_restored(session_id, request_id)
    }
}

/// Serializable snapshot of an unanswered human permission prompt preserved
/// across a planned self-update restart.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPermissionSnapshot {
    pub id: String,
    pub session_id: String,
    pub action: String,
    pub resources: Vec<String>,
    pub request: Value,
}

impl PermissionHandler for PermissionBroker {
    fn resolve(&self, request: PermissionAsk) -> BoxFuture<'static, PermissionDecision> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner
                .state
                .ask(&inner.tx, inner.store.as_deref(), request)
                .await
        })
    }

    fn is_waiting_permission(&self, session_id: &str) -> bool {
        self.inner.state.is_waiting(session_id)
    }
}

fn not_found(request_id: &str) -> ApiError {
    ApiError::not_found(
        "PermissionNotFoundError",
        format!("Permission request not found: {request_id}"),
    )
    .with("requestID", json!(request_id))
}

#[cfg(test)]
mod tests;
