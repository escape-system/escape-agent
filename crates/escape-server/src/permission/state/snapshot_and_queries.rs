

impl State {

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
