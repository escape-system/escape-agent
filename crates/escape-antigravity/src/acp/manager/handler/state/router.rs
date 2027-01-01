use std::collections::{BTreeSet, HashMap};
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
pub(in crate::acp) struct SessionEntry {
    pub(in crate::acp) cwd: PathBuf,
    pub(in crate::acp) mode_id: String,
    pub(in crate::acp) system_prompt_append: Option<String>,
    pub(in crate::acp) config_options: Vec<Value>,
    pub(in crate::acp) broken: bool,
    pub(in crate::acp) policy: AcpSessionPolicy,
    pub(in crate::acp) system_prompt_appended: bool,
    pub(in crate::acp) attached_mcp_servers: BTreeSet<String>,
}

impl SessionEntry {
    pub(in crate::acp) fn summary(&self, session_id: &str) -> AcpSessionSummary {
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

pub(in crate::acp) enum PendingPermissionKind {
    Approval {
        params: RequestPermissionParams,
        tx: oneshot::Sender<RequestPermissionOutcome>,
    },
}

pub(in crate::acp) enum PendingQuestionKind {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) enum ActiveTurnLookup {
    None,
    Unique(String),
    Ambiguous,
}

pub(in crate::acp) struct SharedRouterState {
    pub(in crate::acp) sessions: RwLock<HashMap<String, SessionEntry>>,
    pub(in crate::acp) suppressed_sessions: std::sync::RwLock<HashMap<String, usize>>,
    pub(in crate::acp) active_turn_sessions: std::sync::RwLock<HashMap<String, usize>>,
    pub(in crate::acp) pending_permissions: Mutex<HashMap<String, PendingPermissionKind>>,
    pub(in crate::acp) pending_permission_snapshots:
        Mutex<HashMap<String, PendingPermissionSnapshot>>,
    pub(in crate::acp) pending_questions: Mutex<HashMap<String, PendingQuestionKind>>,
    pub(in crate::acp) pending_question_snapshots: Mutex<HashMap<String, PendingQuestionSnapshot>>,
    pub(in crate::acp) read_repair: Mutex<ReadRepair>,
    pub(in crate::acp) plan_normalizer: Mutex<UpdateStepsPlanNormalizer>,
    pub(in crate::acp) next_id: AtomicU64,
    pub(in crate::acp) events_tx: broadcast::Sender<AcpManagerEvent>,
}

impl std::fmt::Debug for SharedRouterState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedRouterState")
            .field("next_id", &self.next_id)
            .finish_non_exhaustive()
    }
}

impl SharedRouterState {
    pub(in crate::acp) fn new(event_bus_capacity: usize) -> Arc<Self> {
        let (events_tx, _) = broadcast::channel(event_bus_capacity);
        Arc::new(Self {
            sessions: RwLock::new(HashMap::new()),
            suppressed_sessions: std::sync::RwLock::new(HashMap::new()),
            active_turn_sessions: std::sync::RwLock::new(HashMap::new()),
            pending_permissions: Mutex::new(HashMap::new()),
            pending_permission_snapshots: Mutex::new(HashMap::new()),
            pending_questions: Mutex::new(HashMap::new()),
            pending_question_snapshots: Mutex::new(HashMap::new()),
            read_repair: Mutex::new(ReadRepair::new()),
            plan_normalizer: Mutex::new(UpdateStepsPlanNormalizer::new()),
            next_id: AtomicU64::new(0),
            events_tx,
        })
    }

    pub(in crate::acp) fn next_request_id(&self, prefix: &str) -> String {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{prefix}_{n}")
    }

    pub(in crate::acp) fn emit(&self, event: AcpManagerEvent) {
        let _ = self.events_tx.send(event);
    }

    pub(in crate::acp) fn suppress_session(&self, session_id: &str) {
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

    pub(in crate::acp) fn clear_suppressed(&self) {
        self.suppressed_sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(in crate::acp) fn enter_active_turn(&self, session_id: &str) -> usize {
        let mut active = self
            .active_turn_sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = active.entry(session_id.to_owned()).or_insert(0);
        *count += 1;
        *count
    }

    pub(in super::super) fn leave_active_turn(&self, session_id: &str) -> (usize, usize) {
        let mut active = self
            .active_turn_sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session_remaining = if let Some(count) = active.get_mut(session_id) {
            if *count <= 1 {
                active.remove(session_id);
                0
            } else {
                *count -= 1;
                *count
            }
        } else {
            0
        };
        (session_remaining, active.len())
    }

    pub(in super::super) fn is_turn_active(&self, session_id: &str) -> bool {
        self.active_turn_sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .is_some_and(|&count| count > 0)
    }

    pub(in super::super) fn has_active_turns(&self) -> bool {
        !self
            .active_turn_sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    pub(in super::super) fn unique_active_turn_session(&self) -> ActiveTurnLookup {
        let active = self
            .active_turn_sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match active.len() {
            0 => ActiveTurnLookup::None,
            1 => active
                .keys()
                .next()
                .cloned()
                .map_or(ActiveTurnLookup::None, ActiveTurnLookup::Unique),
            _ => ActiveTurnLookup::Ambiguous,
        }
    }

    pub(in super::super) async fn pending_permissions_for_session(
        &self,
        session_id: &str,
    ) -> Vec<PendingPermissionSnapshot> {
        self.pending_permission_snapshots
            .lock()
            .await
            .values()
            .filter(|snap| snap.session_id == session_id)
            .cloned()
            .collect()
    }

    pub(in super::super) async fn pending_questions_for_session(
        &self,
        session_id: &str,
    ) -> Vec<PendingQuestionSnapshot> {
        self.pending_question_snapshots
            .lock()
            .await
            .values()
            .filter(|snap| snap.session_id.as_deref() == Some(session_id))
            .cloned()
            .collect()
    }

    pub(in crate::acp) async fn reemit_pending_snapshots(&self, session_id: Option<&str>) -> usize {
        let perms: Vec<PendingPermissionSnapshot> = self
            .pending_permission_snapshots
            .lock()
            .await
            .values()
            .filter(|snap| session_id.is_none_or(|sid| snap.session_id == sid))
            .cloned()
            .collect();
        let questions: Vec<PendingQuestionSnapshot> = self
            .pending_question_snapshots
            .lock()
            .await
            .values()
            .filter(|snap| session_id.is_none_or(|sid| snap.session_id.as_deref() == Some(sid)))
            .cloned()
            .collect();
        let count = perms.len() + questions.len();
        for request in perms {
            self.emit(AcpManagerEvent::PermissionRequested { request });
        }
        for request in questions {
            self.emit(AcpManagerEvent::QuestionRequested { request });
        }
        count
    }

    pub(in crate::acp) async fn has_pending_for_session(&self, session_id: &str) -> bool {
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
            .any(|snap| snap.session_id.as_deref() == Some(session_id))
    }

    pub(in crate::acp) async fn clear_pending_for_session(&self, session_id: &str) -> usize {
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
                        } => owner.as_deref() == Some(session_id),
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

    pub(in crate::acp) async fn clear_all_pending(&self) {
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
}
