//! Shared ACP session entries, pending request kinds, and router state.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};

use super::super::super::normalize::{
    NormalizedElicitationForm, ReadRepair, UpdateStepsPlanNormalizer,
};
use super::super::super::protocol::{RequestPermissionOutcome, RequestPermissionParams};
use super::super::types::{
    AcpManagerEvent, AcpSessionPolicy, AcpSessionSummary, PendingPermissionSnapshot,
    PendingQuestionSnapshot,
};

#[derive(Debug, Clone)]
pub(in super::super) struct SessionEntry {
    pub(in super::super) cwd: PathBuf,
    pub(in super::super) mode_id: String,
    pub(in super::super) system_prompt_append: Option<String>,
    pub(in super::super) config_options: Vec<Value>,
    pub(in super::super) broken: bool,
    pub(in super::super) policy: AcpSessionPolicy,
    pub(in super::super) system_prompt_appended: bool,
}

impl SessionEntry {
    pub(in super::super) fn summary(&self, session_id: &str) -> AcpSessionSummary {
        AcpSessionSummary {
            session_id: session_id.to_owned(),
            cwd: self.cwd.clone(),
            mode_id: self.mode_id.clone(),
            config_options: self.config_options.clone(),
            broken: self.broken,
            system_prompt_appended: self.system_prompt_appended,
        }
    }
}

pub(in super::super) enum PendingPermissionKind {
    Approval {
        params: RequestPermissionParams,
        tx: oneshot::Sender<RequestPermissionOutcome>,
    },
}

pub(in super::super) enum PendingQuestionKind {
    Interaction {
        params: Box<RequestPermissionParams>,
        tx: oneshot::Sender<RequestPermissionOutcome>,
    },
    Elicitation {
        session_id: Option<String>,
        form: NormalizedElicitationForm,
        tx: oneshot::Sender<Value>,
    },
}

pub(in super::super) struct SharedRouterState {
    pub(in super::super) sessions: RwLock<HashMap<String, SessionEntry>>,
    pub(in super::super) suppressed_sessions: std::sync::RwLock<HashMap<String, usize>>,
    pub(in super::super) active_turn_session_id: std::sync::RwLock<Option<String>>,
    pub(in super::super) pending_permissions: Mutex<HashMap<String, PendingPermissionKind>>,
    pub(in super::super) pending_permission_snapshots:
        Mutex<HashMap<String, PendingPermissionSnapshot>>,
    pub(in super::super) pending_questions: Mutex<HashMap<String, PendingQuestionKind>>,
    pub(in super::super) pending_question_snapshots:
        Mutex<HashMap<String, PendingQuestionSnapshot>>,
    pub(in super::super) read_repair: Mutex<ReadRepair>,
    pub(in super::super) plan_normalizer: Mutex<UpdateStepsPlanNormalizer>,
    pub(in super::super) next_id: AtomicU64,
    pub(in super::super) events_tx: broadcast::Sender<AcpManagerEvent>,
}

impl std::fmt::Debug for SharedRouterState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedRouterState")
            .field("next_id", &self.next_id)
            .finish_non_exhaustive()
    }
}

impl SharedRouterState {
    pub(in super::super) fn next_request_id(&self, prefix: &str) -> String {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{prefix}_{n}")
    }

    pub(in super::super) fn emit(&self, event: AcpManagerEvent) {
        let _ = self.events_tx.send(event);
    }

    pub(in super::super) fn suppress_session(&self, session_id: &str) {
        let mut suppressed = self
            .suppressed_sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *suppressed.entry(session_id.to_owned()).or_insert(0) += 1;
    }

    pub(in super::super) fn unsuppress_session(&self, session_id: &str) {
        let mut suppressed = self
            .suppressed_sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = suppressed.get_mut(session_id) {
            if *count <= 1 {
                suppressed.remove(session_id);
            } else {
                *count -= 1;
            }
        }
    }

    pub(in super::super) fn is_suppressed(&self, session_id: &str) -> bool {
        self.suppressed_sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .is_some_and(|&count| count > 0)
    }

    pub(in super::super) fn clear_suppressed(&self) {
        self.suppressed_sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(in super::super) async fn has_pending_for_session(&self, session_id: &str) -> bool {
        let has_perm = self
            .pending_permission_snapshots
            .lock()
            .await
            .values()
            .any(|snap| snap.session_id == session_id);
        if has_perm {
            return true;
        }
        self.pending_question_snapshots
            .lock()
            .await
            .values()
            .any(|snap| snap.session_id.as_deref() == Some(session_id) || snap.session_id.is_none())
    }

    pub(in super::super) async fn clear_pending_for_session(&self, session_id: &str) -> usize {
        let mut cleared = 0_usize;
        let perms: Vec<(String, PendingPermissionKind)> = {
            let mut lock = self.pending_permissions.lock().await;
            let ids: Vec<String> = lock
                .iter()
                .filter_map(|(id, entry)| {
                    let PendingPermissionKind::Approval { params, .. } = entry;
                    (params.session_id == session_id).then(|| id.clone())
                })
                .collect();
            ids.into_iter()
                .filter_map(|id| lock.remove(&id).map(|entry| (id, entry)))
                .collect()
        };
        if !perms.is_empty() {
            let mut snapshots = self.pending_permission_snapshots.lock().await;
            for (id, _) in &perms {
                snapshots.remove(id);
            }
        }
        for (id, entry) in perms {
            let PendingPermissionKind::Approval { tx, .. } = entry;
            let _ = tx.send(RequestPermissionOutcome::Cancelled);
            self.emit(AcpManagerEvent::PermissionResolved { request_id: id });
            cleared += 1;
        }

        let questions: Vec<(String, PendingQuestionKind)> = {
            let mut lock = self.pending_questions.lock().await;
            let ids: Vec<String> = lock
                .iter()
                .filter_map(|(id, entry)| {
                    let matches = match entry {
                        PendingQuestionKind::Interaction { params, .. } => {
                            params.session_id == session_id
                        }
                        PendingQuestionKind::Elicitation {
                            session_id: owner, ..
                        } => owner.as_deref() == Some(session_id) || owner.is_none(),
                    };
                    matches.then(|| id.clone())
                })
                .collect();
            ids.into_iter()
                .filter_map(|id| lock.remove(&id).map(|entry| (id, entry)))
                .collect()
        };
        if !questions.is_empty() {
            let mut snapshots = self.pending_question_snapshots.lock().await;
            for (id, _) in &questions {
                snapshots.remove(id);
            }
        }
        for (id, entry) in questions {
            match entry {
                PendingQuestionKind::Interaction { tx, .. } => {
                    let _ = tx.send(RequestPermissionOutcome::Cancelled);
                }
                PendingQuestionKind::Elicitation { tx, .. } => {
                    let _ = tx.send(json!({ "action": "cancel" }));
                }
            }
            self.emit(AcpManagerEvent::QuestionResolved { request_id: id });
            cleared += 1;
        }
        cleared
    }

    pub(in super::super) async fn clear_all_pending(&self) {
        let perms: HashMap<String, PendingPermissionKind> = {
            let mut lock = self.pending_permissions.lock().await;
            std::mem::take(&mut *lock)
        };
        self.pending_permission_snapshots.lock().await.clear();
        for (id, entry) in perms {
            let PendingPermissionKind::Approval { tx, .. } = entry;
            let _ = tx.send(RequestPermissionOutcome::Cancelled);
            self.emit(AcpManagerEvent::PermissionResolved { request_id: id });
        }

        let questions: HashMap<String, PendingQuestionKind> = {
            let mut lock = self.pending_questions.lock().await;
            std::mem::take(&mut *lock)
        };
        self.pending_question_snapshots.lock().await.clear();
        for (id, entry) in questions {
            match entry {
                PendingQuestionKind::Interaction { tx, .. } => {
                    let _ = tx.send(RequestPermissionOutcome::Cancelled);
                }
                PendingQuestionKind::Elicitation { tx, .. } => {
                    let _ = tx.send(json!({ "action": "cancel" }));
                }
            }
            self.emit(AcpManagerEvent::QuestionResolved { request_id: id });
        }
    }

    /// Best-effort synchronous cleanup invoked from `Drop` guards so abandoned turns
    /// cancel parked oneshots and clear snapshots immediately, falling back to a
    /// spawned async sweep only when a mutex is momentarily contended.
    pub(in super::super) fn clear_pending_for_session_on_drop(self: &Arc<Self>, session_id: &str) {
        let mut need_async = false;
        let mut orphaned_perm_snapshots = Vec::new();
        if let Ok(mut lock) = self.pending_permissions.try_lock() {
            let ids: Vec<String> = lock
                .iter()
                .filter_map(|(id, entry)| {
                    let PendingPermissionKind::Approval { params, .. } = entry;
                    (params.session_id == session_id).then(|| id.clone())
                })
                .collect();
            let perms: Vec<(String, PendingPermissionKind)> = ids
                .into_iter()
                .filter_map(|id| lock.remove(&id).map(|entry| (id, entry)))
                .collect();
            drop(lock);
            if !perms.is_empty() {
                if let Ok(mut snapshots) = self.pending_permission_snapshots.try_lock() {
                    for (id, _) in &perms {
                        snapshots.remove(id);
                    }
                } else {
                    orphaned_perm_snapshots.extend(perms.iter().map(|(id, _)| id.clone()));
                }
                for (id, entry) in perms {
                    let PendingPermissionKind::Approval { tx, .. } = entry;
                    let _ = tx.send(RequestPermissionOutcome::Cancelled);
                    self.emit(AcpManagerEvent::PermissionResolved { request_id: id });
                }
            }
        } else {
            need_async = true;
        }

        let mut orphaned_question_snapshots = Vec::new();
        if let Ok(mut lock) = self.pending_questions.try_lock() {
            let ids: Vec<String> = lock
                .iter()
                .filter_map(|(id, entry)| {
                    let matches = match entry {
                        PendingQuestionKind::Interaction { params, .. } => {
                            params.session_id == session_id
                        }
                        PendingQuestionKind::Elicitation {
                            session_id: owner, ..
                        } => owner.as_deref() == Some(session_id) || owner.is_none(),
                    };
                    matches.then(|| id.clone())
                })
                .collect();
            let questions: Vec<(String, PendingQuestionKind)> = ids
                .into_iter()
                .filter_map(|id| lock.remove(&id).map(|entry| (id, entry)))
                .collect();
            drop(lock);
            if !questions.is_empty() {
                if let Ok(mut snapshots) = self.pending_question_snapshots.try_lock() {
                    for (id, _) in &questions {
                        snapshots.remove(id);
                    }
                } else {
                    orphaned_question_snapshots.extend(questions.iter().map(|(id, _)| id.clone()));
                }
                for (id, entry) in questions {
                    match entry {
                        PendingQuestionKind::Interaction { tx, .. } => {
                            let _ = tx.send(RequestPermissionOutcome::Cancelled);
                        }
                        PendingQuestionKind::Elicitation { tx, .. } => {
                            let _ = tx.send(json!({ "action": "cancel" }));
                        }
                    }
                    self.emit(AcpManagerEvent::QuestionResolved { request_id: id });
                }
            }
        } else {
            need_async = true;
        }

        if (need_async
            || !orphaned_perm_snapshots.is_empty()
            || !orphaned_question_snapshots.is_empty())
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let shared = Arc::clone(self);
            let sid = session_id.to_owned();
            handle.spawn(async move {
                if !orphaned_perm_snapshots.is_empty() {
                    let mut snapshots = shared.pending_permission_snapshots.lock().await;
                    for id in &orphaned_perm_snapshots {
                        snapshots.remove(id);
                    }
                }
                if !orphaned_question_snapshots.is_empty() {
                    let mut snapshots = shared.pending_question_snapshots.lock().await;
                    for id in &orphaned_question_snapshots {
                        snapshots.remove(id);
                    }
                }
                if need_async {
                    shared.clear_pending_for_session(&sid).await;
                }
            });
        }
    }

    /// Removes one parked permission entry on callback cancellation/drop.
    pub(in super::super) fn remove_pending_permission_on_drop(self: &Arc<Self>, request_id: &str) {
        let mut need_entry = false;
        let mut orphan_snapshot = false;
        if let Ok(mut lock) = self.pending_permissions.try_lock() {
            if let Some(PendingPermissionKind::Approval { tx, .. }) = lock.remove(request_id) {
                drop(lock);
                if let Ok(mut snapshots) = self.pending_permission_snapshots.try_lock() {
                    snapshots.remove(request_id);
                } else {
                    orphan_snapshot = true;
                }
                let _ = tx.send(RequestPermissionOutcome::Cancelled);
                self.emit(AcpManagerEvent::PermissionResolved {
                    request_id: request_id.to_owned(),
                });
            }
        } else {
            need_entry = true;
        }
        if (need_entry || orphan_snapshot)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let shared = Arc::clone(self);
            let id = request_id.to_owned();
            handle.spawn(async move {
                if need_entry {
                    let removed = shared.pending_permissions.lock().await.remove(&id);
                    if let Some(PendingPermissionKind::Approval { tx, .. }) = removed {
                        shared.pending_permission_snapshots.lock().await.remove(&id);
                        let _ = tx.send(RequestPermissionOutcome::Cancelled);
                        shared.emit(AcpManagerEvent::PermissionResolved { request_id: id });
                    }
                } else if orphan_snapshot {
                    shared.pending_permission_snapshots.lock().await.remove(&id);
                }
            });
        }
    }

    /// Removes one parked question entry on callback cancellation/drop.
    pub(in super::super) fn remove_pending_question_on_drop(self: &Arc<Self>, request_id: &str) {
        let mut need_entry = false;
        let mut orphan_snapshot = false;
        if let Ok(mut lock) = self.pending_questions.try_lock() {
            if let Some(entry) = lock.remove(request_id) {
                drop(lock);
                if let Ok(mut snapshots) = self.pending_question_snapshots.try_lock() {
                    snapshots.remove(request_id);
                } else {
                    orphan_snapshot = true;
                }
                match entry {
                    PendingQuestionKind::Interaction { tx, .. } => {
                        let _ = tx.send(RequestPermissionOutcome::Cancelled);
                    }
                    PendingQuestionKind::Elicitation { tx, .. } => {
                        let _ = tx.send(json!({ "action": "cancel" }));
                    }
                }
                self.emit(AcpManagerEvent::QuestionResolved {
                    request_id: request_id.to_owned(),
                });
            }
        } else {
            need_entry = true;
        }
        if (need_entry || orphan_snapshot)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let shared = Arc::clone(self);
            let id = request_id.to_owned();
            handle.spawn(async move {
                if need_entry {
                    let removed = shared.pending_questions.lock().await.remove(&id);
                    if let Some(entry) = removed {
                        shared.pending_question_snapshots.lock().await.remove(&id);
                        match entry {
                            PendingQuestionKind::Interaction { tx, .. } => {
                                let _ = tx.send(RequestPermissionOutcome::Cancelled);
                            }
                            PendingQuestionKind::Elicitation { tx, .. } => {
                                let _ = tx.send(json!({ "action": "cancel" }));
                            }
                        }
                        shared.emit(AcpManagerEvent::QuestionResolved { request_id: id });
                    }
                } else if orphan_snapshot {
                    shared.pending_question_snapshots.lock().await.remove(&id);
                }
            });
        }
    }
}
