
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
}
