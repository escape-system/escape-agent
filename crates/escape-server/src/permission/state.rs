//! In-memory permission state: pending requests, saved-rule mirror and the
//! reply state machine.
//!
//! Every `permission.replied` payload carries `durable`, the honest answer to
//! "did this reply leave anything unwritten?".
//!
//! - `true`: a `reject`/`once` answer (nothing to persist), or an `always`
//!   answer whose rule fully committed to `permission_saved`.
//! - `false`: an `always` answer whose rule could not be written and lives only
//!   in the in-memory mirror of this process. The answer is still in effect
//!   until a restart, and `persist` writes resources one by one, so `false`
//!   does not mean "nothing was written" — a partial write is possible and the
//!   mirror only augments what committed.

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

impl State {
    pub(super) fn publish(tx: &broadcast::Sender<Arc<EventEnvelope>>, kind: &str, data: Value) {
        let _ = tx.send(Arc::new(EventEnvelope::now(kind, data)));
    }

    /// Rules that apply to `session_id`: the in-memory mirror plus, when a store
    /// is attached, the durable rules of the session's project.
    pub(super) async fn rules(&self, store: Option<&Store>, session_id: &str) -> Vec<Rule> {
        let mut rules = self.memory_rules(session_id);
        if let Some(store) = store {
            match durable_rules(store, session_id).await {
                Ok(durable) => rules.extend(durable),
                Err(error) => tracing::warn!(
                    session = %session_id,
                    error = %error,
                    "saved permission lookup failed"
                ),
            }
        }
        rules
    }

    fn memory_rules(&self, session_id: &str) -> Vec<Rule> {
        let saved = self.saved.lock().expect("permission saved");
        saved
            .mirror
            .iter()
            .filter(|rule| rule.session_id == session_id)
            .map(|rule| Rule {
                action: rule.action.clone(),
                resources: rule.resources.clone(),
                durable: false,
            })
            .chain(
                saved
                    .in_flight
                    .iter()
                    .filter(|rule| rule.session_id == session_id)
                    .map(|rule| Rule {
                        action: rule.action.clone(),
                        resources: rule.resources.clone(),
                        durable: false,
                    }),
            )
            .collect()
    }

    /// Remember an `always` answer's unpersisted resources in memory.
    fn remember_resources(&self, session_id: &str, action: &str, resources: Vec<String>) {
        if resources.is_empty() {
            return;
        }
        self.saved
            .lock()
            .expect("permission saved")
            .mirror
            .push(SavedRule {
                session_id: session_id.to_owned(),
                action: action.to_owned(),
                resources,
            });
    }

    fn register_in_flight(&self, entry: &Pending) -> u64 {
        let token = self.next_in_flight.fetch_add(1, Ordering::Relaxed);
        if !entry.resources.is_empty() {
            self.saved
                .lock()
                .expect("permission saved")
                .in_flight
                .push(InFlightRule {
                    token,
                    session_id: entry.session_id.clone(),
                    action: entry.action.clone(),
                    resources: entry.resources.clone(),
                });
        }
        token
    }

    fn finish_in_flight(
        &self,
        token: u64,
        session_id: &str,
        action: &str,
        failed_resources: Vec<String>,
    ) {
        let mut saved = self.saved.lock().expect("permission saved");
        saved.in_flight.retain(|rule| rule.token != token);
        if !failed_resources.is_empty() {
            saved.mirror.push(SavedRule {
                session_id: session_id.to_owned(),
                action: action.to_owned(),
                resources: failed_resources,
            });
        }
    }

    async fn resolve_saved(&self, store: Option<&Store>, request: &PermissionAsk) -> bool {
        let rules = self.rules(store, &request.session_id).await;
        covered(&rules, &request.action, &request.resources)
    }

    pub(super) async fn ask(
        self: &Arc<Self>,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        store: Option<&Store>,
        request: PermissionAsk,
    ) -> PermissionDecision {
        if self.resolve_saved(store, &request).await {
            return PermissionDecision::Allow;
        }

        let id = PermissionRequestId::new();
        let request_id = id.as_str().to_owned();
        let wire = PermissionRequest {
            id: id.clone(),
            session_id: SessionId::from_wire(request.session_id.clone()),
            action: request.action.clone(),
            resources: request.resources.clone(),
            save: None,
            metadata: None,
            source: Some(PermissionSource {
                kind: PermissionSourceKind::Tool,
                message_id: request.message_id.clone(),
                id: request.tool_call_id.clone(),
            }),
            message: request.message.clone(),
        };
        let value = serde_json::to_value(&wire).expect("permission request is serializable");
        let (sender, receiver) = oneshot::channel();

        {
            let mut pending = self.pending.lock().expect("permission pending");
            pending.push(Pending {
                id: request_id.clone(),
                session_id: request.session_id.clone(),
                action: request.action.clone(),
                resources: request.resources.clone(),
                request: value.clone(),
                sender: Some(sender),
            });
            // Publish while holding the lock so a reply can never observe the
            // request before `permission.asked` reached the bus.
            Self::publish(tx, "permission.asked", value);
        }
        // An interrupted execution drops this future; the guard then removes
        // the request and publishes a reject reply so the UI never lists a dead
        // unanswerable prompt.
        let _guard = PendingGuard {
            state: Arc::clone(self),
            tx: tx.clone(),
            id: request_id,
        };

        match receiver.await {
            Ok(decision) => decision,
            Err(_) => PermissionDecision::Deny {
                message: DECLINED.to_owned(),
            },
        }
    }

    pub(super) fn remove_and_publish_cancelled(
        &self,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        request_id: &str,
    ) {
        let removed = {
            let mut pending = self.pending.lock().expect("permission pending");
            pending
                .iter()
                .position(|entry| entry.id == request_id)
                .map(|index| pending.remove(index))
        };
        if let Some(entry) = removed {
            Self::publish(
                tx,
                "permission.replied",
                replied(&entry, PermissionReply::Reject, true),
            );
        }
    }

    /// Apply a `Reject` reply: fail the answered ask, drain every sibling ask
    /// of the same session, publish `permission.replied` for each, and return
    /// restored notes for every entry without a live `oneshot` waiter.
    fn apply_reject(
        &self,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        session_id: &str,
        entry: &Pending,
        sender: Option<oneshot::Sender<PermissionDecision>>,
        message: Option<String>,
    ) -> Vec<RestoredPermissionNote> {
        let mut restored_notes = Vec::new();
        let message = message.unwrap_or_default();
        let detail = (!message.is_empty()).then_some(message.as_str());
        if let Some(sender) = sender {
            let _ = sender.send(PermissionDecision::Deny {
                message: message.clone(),
            });
        } else {
            restored_notes.push(build_restored_note(entry, "reject", detail));
        }
        // A reject leaves no saved state, so it is durable as soon as the asker
        // was failed.
        let durable = true;
        // The answered request is published first, then the siblings it failed
        // (same order as the `always` path).
        Self::publish(
            tx,
            "permission.replied",
            replied(entry, PermissionReply::Reject, durable),
        );
        let drained = {
            let mut pending = self.pending.lock().expect("permission pending");
            let mut drained = Vec::new();
            let mut index = 0;
            while index < pending.len() {
                if pending[index].session_id == session_id {
                    drained.push(pending.remove(index));
                } else {
                    index += 1;
                }
            }
            drained
        };
        for mut sibling in drained {
            if let Some(sender) = sibling.sender.take() {
                let _ = sender.send(PermissionDecision::Deny {
                    message: message.clone(),
                });
            } else {
                restored_notes.push(build_restored_note(&sibling, "reject", detail));
            }
            Self::publish(
                tx,
                "permission.replied",
                replied(&sibling, PermissionReply::Reject, durable),
            );
        }
        restored_notes
    }

    pub(super) fn reply_parts(
        self: &Arc<Self>,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        store: Option<&Arc<Store>>,
        session_id: &str,
        request_id: &str,
        reply: PermissionReply,
        message: Option<String>,
    ) -> Result<(Vec<RestoredPermissionNote>, Option<AlwaysWork>), ApiError> {
        let mut pending = self.pending.lock().expect("permission pending");
        let Some(index) = pending
            .iter()
            .position(|entry| entry.id == request_id && entry.session_id == session_id)
        else {
            return Err(not_found(request_id));
        };
        let mut entry = pending.remove(index);
        let sender = entry.sender.take();
        drop(pending);

        let mut restored_notes = Vec::new();
        let mut always_work = None;

        match reply {
            PermissionReply::Reject => {
                // docs/14: `reject` fails the requester and every pending
                // request of that session. Tools in one step run concurrently,
                // so denying only the answered ask would leave its siblings
                // waiting forever (there is no timeout).
                restored_notes = self.apply_reject(tx, session_id, &entry, sender, message);
            }
            PermissionReply::Once => {
                if let Some(sender) = sender {
                    let _ = sender.send(PermissionDecision::Allow);
                } else {
                    restored_notes.push(build_restored_note(&entry, "once", None));
                }
                // A one-shot allow persists nothing.
                Self::publish(tx, "permission.replied", replied(&entry, reply, true));
            }
            PermissionReply::Always => {
                if let Some(sender) = sender {
                    let _ = sender.send(PermissionDecision::Allow);
                } else {
                    restored_notes.push(build_restored_note(&entry, "always", None));
                }
                if let Some(store) = store {
                    // Register in-flight immediately so a concurrent `ask()`
                    // never double-prompts before persistence completes.
                    let token = self.register_in_flight(&entry);
                    always_work = Some(AlwaysWork {
                        entry,
                        token,
                        store: Arc::clone(store),
                    });
                } else {
                    tracing::warn!(
                        session = %entry.session_id,
                        "no store attached: saved permission rule stays in memory"
                    );
                    restored_notes.extend(self.remember_and_resolve(tx, &entry));
                }
            }
        }
        Ok((restored_notes, always_work))
    }

    /// Persist an `always` answer, update the mirror with only unpersisted
    /// resources, publish `permission.replied`, and auto-resolve covered
    /// siblings (returning restored notes for any drained siblings without a
    /// live waiter).
    pub(super) async fn finish_always(
        self: &Arc<Self>,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        work: AlwaysWork,
    ) -> Vec<RestoredPermissionNote> {
        let AlwaysWork {
            entry,
            token,
            store,
        } = work;
        let failed = persist(&store, &entry).await;
        let durable = failed.is_empty();
        self.finish_in_flight(token, &entry.session_id, &entry.action, failed);
        // Read saved rules and release `store` before publishing so subscribers
        // reacting to `permission.replied` (including restart-style store
        // reopens) never race this task's `Arc<Store>` drop against the
        // exclusive DB lock file.
        let rules = self.rules(Some(&store), &entry.session_id).await;
        drop(store);
        Self::publish(
            tx,
            "permission.replied",
            replied(&entry, PermissionReply::Always, durable),
        );
        self.auto_resolve(tx, &entry.session_id, &rules)
    }

    /// Fallback for synchronous `reply()` when no Tokio runtime is active.
    pub(super) fn fallback_always_no_runtime(
        &self,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        work: &AlwaysWork,
    ) -> Vec<RestoredPermissionNote> {
        tracing::warn!(
            session = %work.entry.session_id,
            "no tokio runtime for the saved permission write: rule stays in memory"
        );
        self.finish_in_flight(
            work.token,
            &work.entry.session_id,
            &work.entry.action,
            work.entry.resources.clone(),
        );
        Self::publish(
            tx,
            "permission.replied",
            replied(&work.entry, PermissionReply::Always, false),
        );
        self.auto_resolve(
            tx,
            &work.entry.session_id,
            &self.memory_rules(&work.entry.session_id),
        )
    }

    /// In-memory `always`: remember the rule, publish the reply and resolve the
    /// covered siblings right away.
    fn remember_and_resolve(
        &self,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        entry: &Pending,
    ) -> Vec<RestoredPermissionNote> {
        self.remember_resources(&entry.session_id, &entry.action, entry.resources.clone());
        Self::publish(
            tx,
            "permission.replied",
            replied(entry, PermissionReply::Always, false),
        );
        self.auto_resolve(tx, &entry.session_id, &self.memory_rules(&entry.session_id))
    }

    /// Allow every other pending request of `session_id` that `rules` fully
    /// cover, in arrival order, publishing each as an `always` resolution.
    ///
    /// A sibling is reported `durable: true` only when a rule that came from
    /// `permission_saved` covers it; one allowed solely by the in-memory mirror
    /// is reported `durable: false`, exactly like a directly answered `always`.
    fn auto_resolve(
        &self,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        session_id: &str,
        rules: &[Rule],
    ) -> Vec<RestoredPermissionNote> {
        let mut resolved = Vec::new();
        let mut restored_notes = Vec::new();
        {
            let mut pending = self.pending.lock().expect("permission pending");
            let mut index = 0;
            while index < pending.len() {
                let entry = &pending[index];
                if entry.session_id == session_id && covered(rules, &entry.action, &entry.resources)
                {
                    let durable = covered_durably(rules, &entry.action, &entry.resources);
                    let mut entry = pending.remove(index);
                    if let Some(sender) = entry.sender.take() {
                        let _ = sender.send(PermissionDecision::Allow);
                    } else {
                        restored_notes.push(build_restored_note(&entry, "always", None));
                    }
                    resolved.push((entry.id, durable));
                } else {
                    index += 1;
                }
            }
        }
        for (request_id, durable) in resolved {
            Self::publish(
                tx,
                "permission.replied",
                json!({
                    "sessionID": session_id,
                    "requestID": request_id,
                    "reply": PermissionReply::Always,
                    "durable": durable,
                }),
            );
        }
        restored_notes
    }

    pub(super) fn pending(&self, session_id: &str) -> Vec<Value> {
        self.pending
            .lock()
            .expect("permission pending")
            .iter()
            .filter(|entry| entry.session_id == session_id)
            .map(|entry| entry.request.clone())
            .collect()
    }

    pub(super) fn request(&self, session_id: &str, request_id: &str) -> Option<Value> {
        self.pending
            .lock()
            .expect("permission pending")
            .iter()
            .find(|entry| entry.id == request_id && entry.session_id == session_id)
            .map(|entry| entry.request.clone())
    }

    pub(super) fn is_waiting(&self, session_id: &str) -> bool {
        self.pending
            .lock()
            .expect("permission pending")
            .iter()
            .any(|entry| entry.session_id == session_id)
    }

    pub(super) fn is_restored(&self, session_id: &str, request_id: &str) -> bool {
        self.pending
            .lock()
            .expect("permission pending")
            .iter()
            .any(|entry| {
                entry.id == request_id && entry.session_id == session_id && entry.sender.is_none()
            })
    }

    pub(super) fn snapshot_pending(&self) -> Vec<super::PendingPermissionSnapshot> {
        let pending = self.pending.lock().expect("permission pending");
        let snapshot: Vec<super::PendingPermissionSnapshot> = pending
            .iter()
            .map(|entry| super::PendingPermissionSnapshot {
                id: entry.id.clone(),
                session_id: entry.session_id.clone(),
                action: entry.action.clone(),
                resources: entry.resources.clone(),
                request: entry.request.clone(),
            })
            .collect();
        let keys: HashSet<(String, String)> = pending
            .iter()
            .map(|entry| (entry.session_id.clone(), entry.id.clone()))
            .collect();
        drop(pending);
        *self
            .snapshotted_for_update
            .lock()
            .expect("permission update snapshot") = Some(keys);
        snapshot
    }

    pub(super) fn restore_pending(
        &self,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        items: Vec<super::PendingPermissionSnapshot>,
    ) -> usize {
        let mut pending = self.pending.lock().expect("permission pending");
        let mut restored = 0;
        for item in items {
            if pending
                .iter()
                .any(|entry| entry.session_id == item.session_id && entry.id == item.id)
            {
                continue;
            }
            let wire = item.request.clone();
            pending.push(Pending {
                id: item.id,
                session_id: item.session_id,
                action: item.action,
                resources: item.resources,
                request: item.request,
                sender: None,
            });
            Self::publish(tx, "permission.asked", wire);
            restored += 1;
        }
        restored
    }

    /// Clear snapshotted pending prompts silently for a planned self-update
    /// restart; reject and log any prompts created after `snapshot_pending()`.
    pub(super) fn clear_for_update(&self, tx: &broadcast::Sender<Arc<EventEnvelope>>) {
        let snapshotted = self
            .snapshotted_for_update
            .lock()
            .expect("permission update snapshot")
            .take();
        let drained: Vec<Pending> =
            std::mem::take(&mut *self.pending.lock().expect("permission pending"));
        let Some(snap_keys) = snapshotted else {
            return;
        };
        for mut entry in drained {
            if snap_keys.contains(&(entry.session_id.clone(), entry.id.clone())) {
                continue;
            }
            tracing::warn!(
                session = %entry.session_id,
                request = %entry.id,
                action = %entry.action,
                "permission ask arrived after snapshot_pending() during self-update restart; rejecting"
            );
            if let Some(sender) = entry.sender.take() {
                let _ = sender.send(PermissionDecision::Deny {
                    message: DECLINED.to_owned(),
                });
            }
            Self::publish(
                tx,
                "permission.replied",
                replied(&entry, PermissionReply::Reject, true),
            );
        }
    }

    pub(super) fn reject_all(&self, tx: &broadcast::Sender<Arc<EventEnvelope>>, message: &str) {
        let drained: Vec<Pending> =
            std::mem::take(&mut *self.pending.lock().expect("permission pending"));
        for mut entry in drained {
            if let Some(sender) = entry.sender.take() {
                let _ = sender.send(PermissionDecision::Deny {
                    message: message.to_owned(),
                });
            }
            Self::publish(
                tx,
                "permission.replied",
                json!({
                    "sessionID": entry.session_id,
                    "requestID": entry.id,
                    "reply": "reject",
                    // A reject persists nothing, so it is durable once sent.
                    "durable": true,
                }),
            );
        }
    }
}

fn build_restored_note(
    entry: &Pending,
    reply: &str,
    message: Option<&str>,
) -> RestoredPermissionNote {
    let resources_text = entry.resources.join(", ");
    let detail = message.map(|m| format!(" (note: {m})")).unwrap_or_default();
    let text = format!(
        "<permission-reply requestID=\"{}\" action=\"{}\" resources=\"{resources_text}\" reply=\"{reply}\">\n\
         Your permission prompt restored across a self-update restart has been answered: {reply}{detail}.\n\
         Continue accordingly.\n\
         </permission-reply>",
        entry.id, entry.action
    );
    RestoredPermissionNote {
        session_id: entry.session_id.clone(),
        message_id: format!("msg_perm_resume_{}", entry.id),
        request_id: entry.id.clone(),
        reply: reply.to_owned(),
        text,
    }
}

/// Durably enqueue and publish `session.inbox.enqueued` (with the session's
/// stored directory) for restored permission notes on the synchronous `reply()`
/// fallback path.
pub(super) async fn enqueue_and_publish_restored_notes(
    tx: broadcast::Sender<Arc<EventEnvelope>>,
    store: Arc<Store>,
    notes: Vec<RestoredPermissionNote>,
) {
    for note in notes {
        enqueue_and_publish_one_note(&tx, &store, note).await;
    }
}

async fn enqueue_and_publish_one_note(
    tx: &broadcast::Sender<Arc<EventEnvelope>>,
    store: &Store,
    note: RestoredPermissionNote,
) {
    let item = match store
        .enqueue(NewInbox {
            id: note.message_id.clone(),
            session_id: note.session_id.clone(),
            kind: "synthetic".to_owned(),
            payload: note.payload(),
            delivery: escape_store::Delivery::Steer,
        })
        .await
    {
        Ok(item) => item,
        Err(StoreError::Conflict(_)) => {
            tracing::warn!(
                session = %note.session_id,
                request = %note.request_id,
                "restored permission reply note already enqueued"
            );
            return;
        }
        Err(error) => {
            tracing::error!(
                session = %note.session_id,
                request = %note.request_id,
                %error,
                "failed to enqueue restored permission reply note"
            );
            return;
        }
    };
    let directory = store
        .get_session(&note.session_id)
        .await
        .ok()
        .flatten()
        .and_then(|session| {
            session
                .pointer("/location/directory")
                .and_then(Value::as_str)
                .filter(|dir| !dir.is_empty())
                .map(str::to_owned)
        });
    let Ok(wire_item) = serde_json::from_value::<InboxItem>(item) else {
        tracing::error!(
            session = %note.session_id,
            request = %note.request_id,
            "restored permission inbox row is not a wire item"
        );
        return;
    };
    let payload = SessionInboxEnqueued {
        session_id: SessionId::from_wire(&note.session_id),
        inbox_id: MessageId::from_wire(&note.message_id),
        item: wire_item,
    }
    .data();
    let id = EventId::new();
    let created = now_millis();
    match store
        .append_event(escape_store::NewEvent {
            id: id.as_str().to_owned(),
            aggregate_id: note.session_id.clone(),
            kind: SessionInboxEnqueued::TYPE.to_owned(),
            data: payload.clone(),
            durable: true,
            version: SessionInboxEnqueued::VERSION,
            created,
        })
        .await
    {
        Ok(seq) => {
            let envelope = EventEnvelope::from_parts(
                id,
                Some(created),
                SessionInboxEnqueued::TYPE,
                None,
                directory.map(|dir| EventLocation { directory: dir }),
                payload,
                Some(Durable {
                    aggregate_id: note.session_id.clone(),
                    seq,
                    version: SessionInboxEnqueued::VERSION,
                }),
            );
            let _ = tx.send(Arc::new(envelope));
        }
        Err(error) => {
            tracing::error!(
                session = %note.session_id,
                request = %note.request_id,
                %error,
                "failed to append session.inbox.enqueued for restored permission note"
            );
        }
    }
}
