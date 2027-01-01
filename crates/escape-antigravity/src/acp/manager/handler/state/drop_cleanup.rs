

impl SharedRouterState {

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
                        } => owner.as_deref() == Some(session_id),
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

    /// Best-effort synchronous cleanup of unowned (`session_id: None`)
    /// elicitations invoked only once all active turns have ended.
    pub(in super::super) fn clear_unowned_elicitations_on_drop(self: &Arc<Self>) {
        let mut need_async = false;
        let mut orphaned_question_snapshots = Vec::new();
        if let Ok(mut lock) = self.pending_questions.try_lock() {
            let questions = drain_unowned_elicitations(&mut lock);
            drop(lock);
            if !questions.is_empty() {
                if let Ok(mut snapshots) = self.pending_question_snapshots.try_lock() {
                    for (id, _) in &questions {
                        snapshots.remove(id);
                    }
                } else {
                    orphaned_question_snapshots.extend(questions.iter().map(|(id, _)| id.clone()));
                }
                self.cancel_elicitation_entries(questions);
            }
        } else {
            need_async = true;
        }

        if (need_async || !orphaned_question_snapshots.is_empty())
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let shared = Arc::clone(self);
            handle.spawn(async move {
                if !orphaned_question_snapshots.is_empty() {
                    let mut snapshots = shared.pending_question_snapshots.lock().await;
                    for id in &orphaned_question_snapshots {
                        snapshots.remove(id);
                    }
                }
                if need_async {
                    shared.clear_unowned_elicitations_if_idle().await;
                }
            });
        }
    }

    async fn clear_unowned_elicitations_if_idle(&self) {
        if !self
            .active_turn_sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
        {
            return;
        }
        let questions = {
            let mut lock = self.pending_questions.lock().await;
            drain_unowned_elicitations(&mut lock)
        };
        if questions.is_empty() {
            return;
        }
        let mut snapshots = self.pending_question_snapshots.lock().await;
        for (id, _) in &questions {
            snapshots.remove(id);
        }
        drop(snapshots);
        self.cancel_elicitation_entries(questions);
    }

    fn cancel_elicitation_entries(&self, questions: Vec<(String, PendingQuestionKind)>) {
        for (id, entry) in questions {
            if let PendingQuestionKind::Elicitation { tx, .. } = entry {
                let _ = tx.send(json!({ "action": "cancel" }));
            }
            self.emit(AcpManagerEvent::QuestionResolved { request_id: id });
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


fn drain_unowned_elicitations(
    lock: &mut HashMap<String, PendingQuestionKind>,
) -> Vec<(String, PendingQuestionKind)> {
    let ids: Vec<String> = lock
        .iter()
        .filter(|(_, entry)| {
            matches!(
                entry,
                PendingQuestionKind::Elicitation {
                    session_id: None,
                    ..
                }
            )
        })
        .map(|(id, _)| id.clone())
        .collect();
    ids.into_iter()
        .filter_map(|id| lock.remove(&id).map(|entry| (id, entry)))
        .collect()
}
