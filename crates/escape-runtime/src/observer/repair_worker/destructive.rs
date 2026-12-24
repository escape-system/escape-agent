use std::collections::{HashSet, VecDeque};

use escape_observer::RepairOutcome;
use escape_observer::clock::process_mono_ms;
use escape_store::SessionNodeRow;

use crate::runtime::CheckpointInfo;
use crate::runtime::liveness::DestructiveRecord;
use crate::runtime::{Runtime, RuntimeError};

use super::refused;

fn logical_parent(node: &SessionNodeRow) -> Option<String> {
    node.coordinator_id
        .clone()
        .or_else(|| node.peer_id.clone())
        .or_else(|| node.parent_id.clone())
}

impl Runtime {
    fn repair_budget_window_ms(&self) -> i64 {
        self.observer()
            .map_or(600_000, |engine| engine.config().budget_window_ms.max(1))
    }

    /// Record a non-destructive ladder attempt for the target keys.
    pub(super) fn record_ladder_attempt(&self, keys: &[String]) {
        let now = process_mono_ms();
        self.inner
            .liveness
            .lock()
            .expect("liveness")
            .record_attempt(keys, now);
    }

    /// Suppress a duplicate destructive repair for the same target within the
    /// budget window and current progress epoch.
    pub(super) fn duplicate_destructive_guard(
        &self,
        kind: &'static str,
        target: &str,
        keys: &[String],
    ) -> Option<RepairOutcome> {
        let now = process_mono_ms();
        let window = self.repair_budget_window_ms();
        let duplicate = {
            let mut state = self.inner.liveness.lock().expect("liveness");
            state.prune(now, window);
            state.duplicate_destructive(keys, kind, now, window)
        };
        duplicate.then(|| {
            refused(format!(
                "duplicate destructive repair suppressed: {kind} on {target}"
            ))
        })
    }

    /// Runtime-side destructive repair gate: reject duplicates, reject
    /// cancel/interrupt of a parent/coordinator with active descendants,
    /// require a prior non-destructive ladder attempt in the current epoch,
    /// and write a durable checkpoint before the action. A failed checkpoint
    /// aborts the action and falls back to a durable `Notify`.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn destructive_guard(
        &self,
        kind: &'static str,
        target: &str,
        session_id: &str,
        _call_id: Option<&str>,
        keys: &[String],
        check_active_descendant: bool,
        require_prior_attempt: bool,
    ) -> Result<CheckpointInfo, RepairOutcome> {
        if let Some(outcome) = self.duplicate_destructive_guard(kind, target, keys) {
            return Err(outcome);
        }
        if check_active_descendant && self.session_has_active_descendant(session_id).await {
            return Err(refused(format!(
                "cannot apply {kind} to {target}: session {session_id} has active child/descendant sessions; only the offending child may be targeted"
            )));
        }
        if require_prior_attempt {
            let now = process_mono_ms();
            let window = self.repair_budget_window_ms();
            let has_attempt = {
                let mut state = self.inner.liveness.lock().expect("liveness");
                state.prune(now, window);
                state.has_attempt(keys, now, window)
            };
            if !has_attempt {
                return Err(refused(format!(
                    "destructive repair {kind} rejected: requires a prior non-destructive attempt (notify/steer/requeue/checkpoint) for {target} in the current epoch"
                )));
            }
        }
        let step = self.current_step(session_id).filter(|step| *step > 0);
        match self
            .write_checkpoint(session_id, "observer.repair", step)
            .await
        {
            Ok(checkpoint) => Ok(checkpoint),
            Err(error) => {
                let detail = format!(
                    "destructive repair {kind} aborted for {session_id}: checkpoint failed ({error}); the action was not performed"
                );
                let text = format!("[observer notify] {detail}");
                let fallback = self.fallback_notify(session_id, &text).await;
                Err(refused(match fallback {
                    Ok(()) => format!("{detail}; delivered observer notify fallback"),
                    Err(notify_error) => {
                        format!("{detail}; notify fallback failed ({notify_error})")
                    }
                }))
            }
        }
    }

    /// Record a destructive repair after it was applied (duplicate guard).
    pub(super) fn mark_destructive(
        &self,
        kind: &'static str,
        session_id: &str,
        call_id: Option<&str>,
        keys: &[String],
    ) {
        self.inner
            .liveness
            .lock()
            .expect("liveness")
            .record_destructive(DestructiveRecord {
                keys: keys.to_vec(),
                kind,
                session_id: session_id.to_owned(),
                call_id: call_id.map(str::to_owned),
                at_mono_ms: process_mono_ms(),
            });
    }

    /// Whether `session_id` has any busy/waiting child or logical descendant.
    pub(super) async fn session_has_active_descendant(&self, session_id: &str) -> bool {
        let Ok(Some(node)) = self.inner.config.store.session_node(session_id).await else {
            return false;
        };
        let nodes = self
            .inner
            .config
            .store
            .session_tree(&node.root_id, 500)
            .await
            .unwrap_or_default();
        let mut seen = HashSet::new();
        seen.insert(session_id.to_owned());
        let mut queue = VecDeque::from([session_id.to_owned()]);
        while let Some(parent) = queue.pop_front() {
            for row in &nodes {
                if logical_parent(row).as_deref() != Some(parent.as_str()) {
                    continue;
                }
                if !seen.insert(row.id.clone()) {
                    continue;
                }
                if matches!(
                    row.status.as_str(),
                    "busy" | "waiting_permission" | "retrying"
                ) || row.idle_reason.as_deref() == Some("retry")
                    || self.is_actor_running(&row.id)
                {
                    return true;
                }
                queue.push_back(row.id.clone());
            }
        }
        false
    }

    /// Durable non-interrupting `Notify` fallback.
    pub(super) async fn fallback_notify(
        &self,
        session: &str,
        text: &str,
    ) -> Result<(), RuntimeError> {
        let root = self
            .session_root(session)
            .await
            .unwrap_or_else(|_| session.to_owned());
        let mut extra = serde_json::Map::new();
        extra.insert("fallback".to_owned(), serde_json::Value::Bool(true));
        self.deliver_observer_note(
            session,
            &root,
            text,
            escape_store::Delivery::Steer,
            "notify",
            Some(extra),
        )
        .await
        .map(|_| ())
    }
}
