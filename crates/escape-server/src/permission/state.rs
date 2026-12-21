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

use std::sync::{Arc, Mutex};

use escape_runtime::{PermissionAsk, PermissionDecision};
use escape_store::Store;
use escape_types::permission::{
    PermissionReply, PermissionRequest, PermissionSource, PermissionSourceKind,
};
use escape_types::{ApiError, EventEnvelope, PermissionRequestId, SessionId};
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};

use super::rules::{durable_rules, persist};
use super::{DECLINED, PendingGuard, not_found};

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

#[derive(Debug, Default)]
pub(super) struct State {
    pub(super) pending: Mutex<Vec<Pending>>,
    /// In-memory mirror of `always` answers. Only populated when a durable rule
    /// could not be written, so deleting a `psv_` row always takes effect.
    saved: Mutex<Vec<SavedRule>>,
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
        self.saved
            .lock()
            .expect("permission saved")
            .iter()
            .filter(|rule| rule.session_id == session_id)
            .map(|rule| Rule {
                action: rule.action.clone(),
                resources: rule.resources.clone(),
                durable: false,
            })
            .collect()
    }

    /// Remember an `always` answer whose durable write did not commit.
    fn remember(&self, entry: &Pending) {
        if entry.resources.is_empty() {
            return;
        }
        self.saved
            .lock()
            .expect("permission saved")
            .push(SavedRule {
                session_id: entry.session_id.clone(),
                action: entry.action.clone(),
                resources: entry.resources.clone(),
            });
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
        // the request so the UI never lists an unanswerable question.
        let _guard = PendingGuard {
            state: Arc::clone(self),
            id: request_id,
        };

        match receiver.await {
            Ok(decision) => decision,
            Err(_) => PermissionDecision::Deny {
                message: DECLINED.to_owned(),
            },
        }
    }

    pub(super) fn remove(&self, request_id: &str) {
        let mut pending = self.pending.lock().expect("permission pending");
        if let Some(index) = pending.iter().position(|entry| entry.id == request_id) {
            pending.remove(index);
        }
    }

    pub(super) fn reply(
        self: &Arc<Self>,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        store: Option<&Arc<Store>>,
        session_id: &str,
        request_id: &str,
        reply: PermissionReply,
        message: Option<String>,
    ) -> Result<(), ApiError> {
        let mut pending = self.pending.lock().expect("permission pending");
        let Some(index) = pending
            .iter()
            .position(|entry| entry.id == request_id && entry.session_id == session_id)
        else {
            return Err(not_found(request_id));
        };
        let mut entry = pending.remove(index);
        let sender = entry.sender.take();
        let restored_without_live_waiter = sender.is_none();
        drop(pending);

        match reply {
            PermissionReply::Reject => {
                // docs/14: `reject` fails the requester and every pending
                // request of that session. Tools in one step run concurrently,
                // so denying only the answered ask would leave its siblings
                // waiting forever (there is no timeout).
                let message = message.unwrap_or_default();
                if let Some(sender) = sender {
                    let _ = sender.send(PermissionDecision::Deny {
                        message: message.clone(),
                    });
                } else if restored_without_live_waiter && let Some(store) = store {
                    enqueue_restored_permission_note(
                        store,
                        &entry.session_id,
                        &entry.id,
                        &entry.action,
                        &entry.resources,
                        "reject",
                        (!message.is_empty()).then_some(message.as_str()),
                    );
                }
                // A reject leaves no saved state, so it is durable as soon as
                // the asker was failed.
                let durable = true;
                // The answered request is published first, then the siblings
                // it failed (same order as the `always` path).
                Self::publish(tx, "permission.replied", replied(&entry, reply, durable));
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
                    }
                    Self::publish(tx, "permission.replied", replied(&sibling, reply, durable));
                }
            }
            PermissionReply::Once => {
                if let Some(sender) = sender {
                    let _ = sender.send(PermissionDecision::Allow);
                } else if restored_without_live_waiter && let Some(store) = store {
                    enqueue_restored_permission_note(
                        store,
                        &entry.session_id,
                        &entry.id,
                        &entry.action,
                        &entry.resources,
                        "once",
                        None,
                    );
                }
                // A one-shot allow persists nothing.
                Self::publish(tx, "permission.replied", replied(&entry, reply, true));
            }
            PermissionReply::Always => {
                if let Some(sender) = sender {
                    let _ = sender.send(PermissionDecision::Allow);
                } else if restored_without_live_waiter && let Some(store) = store {
                    enqueue_restored_permission_note(
                        store,
                        &entry.session_id,
                        &entry.id,
                        &entry.action,
                        &entry.resources,
                        "always",
                        None,
                    );
                }
                self.always(tx, store, entry);
            }
        }
        Ok(())
    }

    /// Turn an `always` answer into a durable rule, then publish and
    /// auto-resolve the covered siblings. Falls back to the in-memory mirror
    /// when there is no store or no runtime to write on.
    fn always(
        self: &Arc<Self>,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        store: Option<&Arc<Store>>,
        entry: Pending,
    ) {
        let Some(store) = store else {
            tracing::warn!(
                session = %entry.session_id,
                "no store attached: saved permission rule stays in memory"
            );
            self.remember_and_resolve(tx, &entry);
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                session = %entry.session_id,
                "no tokio runtime for the saved permission write: rule stays in memory"
            );
            self.remember_and_resolve(tx, &entry);
            return;
        };
        let state = Arc::clone(self);
        let tx = tx.clone();
        let store = Arc::clone(store);
        handle.spawn(async move {
            // Write first, event second: a received `permission.replied` means
            // the rule committed, or — when `durable` is false — that it lives
            // only in this process's memory until a restart.
            let durable = persist(&store, &entry).await;
            if !durable {
                state.remember(&entry);
            }
            // Read saved rules and release `store` before publishing so
            // subscribers reacting to `permission.replied` (including
            // restart-style store reopens) never race this task's `Arc<Store>`
            // drop against the exclusive DB lock file.
            let rules = state.rules(Some(&store), &entry.session_id).await;
            drop(store);
            State::publish(
                &tx,
                "permission.replied",
                replied(&entry, PermissionReply::Always, durable),
            );
            state.auto_resolve(&tx, &entry.session_id, &rules);
        });
    }

    /// In-memory `always`: remember the rule, publish the reply and resolve the
    /// covered siblings right away.
    fn remember_and_resolve(&self, tx: &broadcast::Sender<Arc<EventEnvelope>>, entry: &Pending) {
        self.remember(entry);
        Self::publish(
            tx,
            "permission.replied",
            replied(entry, PermissionReply::Always, false),
        );
        self.auto_resolve(tx, &entry.session_id, &self.memory_rules(&entry.session_id));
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
    ) {
        let mut resolved = Vec::new();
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
        self.pending
            .lock()
            .expect("permission pending")
            .iter()
            .map(|entry| super::PendingPermissionSnapshot {
                id: entry.id.clone(),
                session_id: entry.session_id.clone(),
                action: entry.action.clone(),
                resources: entry.resources.clone(),
                request: entry.request.clone(),
            })
            .collect()
    }

    pub(super) fn restore_pending(
        &self,
        tx: &broadcast::Sender<Arc<EventEnvelope>>,
        items: Vec<super::PendingPermissionSnapshot>,
    ) -> usize {
        let mut pending = self.pending.lock().expect("permission pending");
        let mut restored = 0;
        for item in items {
            if pending.iter().any(|entry| entry.id == item.id) {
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

    /// Clear in-memory pending prompts without rejecting them on the wire
    /// (used right after snapshotting them for a planned self-update restart).
    pub(super) fn clear_for_update(&self) {
        self.pending.lock().expect("permission pending").clear();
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

fn enqueue_restored_permission_note(
    store: &Arc<Store>,
    session_id: &str,
    request_id: &str,
    action: &str,
    resources: &[String],
    reply: &str,
    message: Option<&str>,
) {
    let store = Arc::clone(store);
    let session_id = session_id.to_owned();
    let request_id = request_id.to_owned();
    let action = action.to_owned();
    let resources_text = resources.join(", ");
    let reply = reply.to_owned();
    let detail = message.map(|m| format!(" (note: {m})")).unwrap_or_default();
    let text = format!(
        "<permission-reply requestID=\"{request_id}\" action=\"{action}\" resources=\"{resources_text}\" reply=\"{reply}\">\n\
         Your permission prompt restored across a self-update restart has been answered: {reply}{detail}.\n\
         Continue accordingly.\n\
         </permission-reply>"
    );
    let id = format!("msg_perm_resume_{request_id}");
    tokio::spawn(async move {
        let _ = store
            .enqueue(escape_store::NewInbox {
                id,
                session_id,
                kind: "synthetic".to_owned(),
                payload: json!({
                    "text": text,
                    "metadata": {
                        "source": "permission_resume",
                        "requestID": request_id,
                        "reply": reply,
                    }
                }),
                delivery: escape_store::Delivery::Steer,
            })
            .await;
    });
}
