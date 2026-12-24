use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use escape_types::payload::{
    CompactionTrigger, SessionCompactionFailed, SessionExecutionInterrupted,
};
use escape_types::{InterruptReason, MessageId, StructuredError};
use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

use super::mission::RehydratedMission;
use super::repair::repair_compaction;

/// Durable state rehydrated by the boot pass and consumed by `Runtime::start`.
pub(crate) struct RecoveryOutcome {
    /// Sessions whose interrupted execution/retry is resumable.
    pub(crate) interrupted: Vec<(String, Option<String>)>,
    /// Active missions with plan nodes and latest non-recovery checkpoint.
    pub(crate) missions: Vec<RehydratedMission>,
    /// Sessions that already have a deliverable inbox row at boot.
    pub(crate) inbox_woken: Vec<String>,
}

impl Runtime {
    #[allow(clippy::too_many_lines)] // boot repair: rows + terminals + settle + wake
    pub(crate) async fn recover(&self) -> Result<RecoveryOutcome, RuntimeError> {
        let mut sessions = self.list_all_sessions().await?;
        // Repair descendants before ancestors so a parent inspecting
        // `recovered_child_outcome` sees its crashed child's settled outcome
        // rather than `None`.
        order_children_first(&mut sessions);
        let mut repaired = Vec::new();
        let mut resume_candidates: Vec<(String, Option<String>)> = Vec::new();
        for session in &sessions {
            let Some(id) = session.get("id").and_then(Value::as_str) else {
                continue;
            };
            let idle_reason = session
                .get("idleReason")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let was_busy = is_session_busy(session);
            if was_busy {
                resume_candidates.push((id.to_owned(), idle_reason));
            } else if session.get("idleReason").and_then(Value::as_str) == Some("retry") {
                resume_candidates.push((id.to_owned(), Some("retry".to_owned())));
            }
            let directory = session
                .get("location")
                .and_then(|location| location.get("directory"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let mut changed = false;
            for message in self.list_all_messages(id).await? {
                let repaired = match message.get("type").and_then(Value::as_str) {
                    Some("assistant") => self.repair_assistant(&message).await?,
                    Some("compaction") => repair_compaction(&message),
                    _ => None,
                };
                if let Some(body) = repaired {
                    // Capture the evidence a `session.compaction.failed` needs
                    // before the body is consumed by the commit below.
                    let compaction_event = (message.get("type").and_then(Value::as_str)
                        == Some("compaction"))
                    .then(|| {
                        (
                            body.get("reason")
                                .and_then(Value::as_str)
                                .unwrap_or("auto")
                                .to_owned(),
                            body.get("trigger").and_then(|value| {
                                serde_json::from_value::<CompactionTrigger>(value.clone()).ok()
                            }),
                            body.get("inboxID")
                                .and_then(Value::as_str)
                                .map(|inbox| MessageId::from_wire(inbox.to_owned())),
                        )
                    });
                    let repaired_id = message_id(&message).to_owned();
                    self.inner
                        .config
                        .store
                        .update_message(id, &repaired_id, body)
                        .await?;
                    changed = true;
                    // The failed status is durable before the event describes
                    // it: a kill -9 between the two leaves a terminal event on
                    // the next boot instead of a row that silently flipped.
                    if let Some((reason, trigger, inbox_id)) = compaction_event {
                        self.emit(
                            id,
                            &directory,
                            SessionCompactionFailed {
                                session_id: Self::session_id(id),
                                reason,
                                error: StructuredError::new(
                                    "CompactionAbortedError",
                                    "The server restarted while compaction was running.",
                                ),
                                input_id: Some(MessageId::from_wire(repaired_id)),
                                cost: None,
                                tokens: None,
                                inbox_id,
                                trigger,
                            },
                        )
                        .await?;
                    }
                }
            }
            if changed || was_busy {
                // Commit the durable idle transition before publishing
                // `session.execution.interrupted` so `session_v2`, `roster`,
                // and parent `recovered_child_outcome` never observe a dead
                // session as still `busy`.
                match self.execution_window(id).await? {
                    ExecutionWindow::NeedsTerminal => {
                        self.inner
                            .config
                            .store
                            .mark_session_idle_with_reason(
                                id,
                                escape_types::now_millis(),
                                "interrupted",
                                Some("shutdown"),
                            )
                            .await?;
                        self.emit(
                            id,
                            &directory,
                            SessionExecutionInterrupted {
                                session_id: Self::session_id(id),
                                reason: InterruptReason::Shutdown,
                            },
                        )
                        .await?;
                    }
                    ExecutionWindow::Settled(outcome) if was_busy => {
                        let reason = (outcome == "interrupted").then_some("shutdown");
                        self.inner
                            .config
                            .store
                            .mark_session_idle_with_reason(
                                id,
                                escape_types::now_millis(),
                                outcome,
                                reason,
                            )
                            .await?;
                    }
                    ExecutionWindow::Settled(_) => {}
                }
                repaired.push(id.to_owned());
            } else if session.get("outcome").and_then(Value::as_str).is_some()
                && (session.get("parentID").and_then(Value::as_str).is_some()
                    || session
                        .pointer("/metadata/peerID")
                        .and_then(Value::as_str)
                        .is_some()
                    || session
                        .pointer("/metadata/coordinatorID")
                        .and_then(Value::as_str)
                        .is_some())
            {
                // A child may have committed its durable idle outcome before
                // crash while the parent watcher died before delivering it.
                // `settle_recovered_child` is idempotent against the parent
                // transcript and pending inbox.
                repaired.push(id.to_owned());
            }
        }

        // A child repaired by boot recovery must settle to its parent: the
        // process-local watcher died with the old process, so without this the
        // parent keeps a `status:"running"` subagent tool forever and the child
        // failure is never delivered. Deliver exactly once (deduped against the
        // parent transcript and pending inbox).
        for child in &repaired {
            if let Err(error) = self.settle_recovered_child(child).await {
                tracing::warn!(
                    session = %child,
                    error = %error,
                    "recovered child could not be settled to its parent"
                );
            }
        }

        self.reconcile_verification_records(&sessions).await?;
        self.reattach_verification_watchers(&sessions).await?;
        self.restore_pending_retries().await;
        let recovered_deploys = crate::job::deploy::recover_deploy_runs(
            &self.inner.config.store,
            Some(self.inner.config.sink.as_ref()),
            self.jobs().as_deref(),
        )
        .await?;
        if recovered_deploys > 0 {
            tracing::info!(count = recovered_deploys, "recovered open deploy runs");
        }
        let missions = self.rehydrate_active_missions(&sessions).await?;

        let mut wake = Vec::new();
        for session in &sessions {
            let Some(id) = session.get("id").and_then(Value::as_str) else {
                continue;
            };
            if self.next_deliverable(id).await?.is_some() {
                wake.push(id.to_owned());
            }
        }
        let inbox_woken = wake.clone();
        for chunk in wake.chunks(8) {
            let mut set = tokio::task::JoinSet::new();
            for id in chunk {
                let runtime = self.clone();
                let id = id.clone();
                set.spawn(async move { runtime.notify(&id).await });
            }
            while let Some(result) = set.join_next().await {
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        tracing::warn!(error = %error, "recovery notify failed");
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "recovery notify task failed");
                    }
                }
            }
        }
        Ok(RecoveryOutcome {
            interrupted: resume_candidates,
            missions,
            inbox_woken,
        })
    }
}

fn message_id(message: &Value) -> &str {
    message
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

enum ExecutionWindow {
    NeedsTerminal,
    Settled(&'static str),
}

fn is_session_busy(session: &Value) -> bool {
    let Some(busy) = session.pointer("/time/busy").and_then(Value::as_i64) else {
        return false;
    };
    session
        .pointer("/time/idle")
        .and_then(Value::as_i64)
        .is_none_or(|idle| busy > idle)
}

fn order_children_first(sessions: &mut [Value]) {
    let parents: HashMap<String, Option<String>> = sessions
        .iter()
        .filter_map(|session| {
            let id = session.get("id").and_then(Value::as_str)?.to_owned();
            let parent = session
                .pointer("/metadata/coordinatorID")
                .and_then(Value::as_str)
                .or_else(|| session.pointer("/metadata/peerID").and_then(Value::as_str))
                .or_else(|| session.get("parentID").and_then(Value::as_str))
                .map(str::to_owned);
            Some((id, parent))
        })
        .collect();
    let depth_of = |id: &str| -> usize {
        let mut depth = 0_usize;
        let mut cursor = id;
        let mut seen = HashSet::new();
        while let Some(Some(parent)) = parents.get(cursor) {
            if !seen.insert(cursor) {
                break;
            }
            depth += 1;
            cursor = parent.as_str();
        }
        depth
    };
    sessions.sort_by_key(|session| {
        let depth = session
            .get("id")
            .and_then(Value::as_str)
            .map_or(0, depth_of);
        Reverse(depth)
    });
}

impl Runtime {
    /// Inspects the session's durable event log to determine whether the latest
    /// execution already closed with a terminal event or still needs
    /// `session.execution.interrupted`.
    async fn execution_window(&self, session: &str) -> Result<ExecutionWindow, RuntimeError> {
        let mut after = 0;
        let mut last_terminal: Option<&'static str> = None;
        let mut open_after_terminal = false;
        loop {
            let events = self
                .inner
                .config
                .store
                .events_after(session, after, 1_000)
                .await?;
            let Some(last) = events.last() else {
                return Ok(match (last_terminal, open_after_terminal) {
                    (Some(outcome), false) => ExecutionWindow::Settled(outcome),
                    _ => ExecutionWindow::NeedsTerminal,
                });
            };
            for event in &events {
                match event.kind.as_str() {
                    "session.execution.started" => {
                        open_after_terminal = true;
                    }
                    "session.execution.succeeded" => {
                        last_terminal = Some("succeeded");
                        open_after_terminal = false;
                    }
                    "session.execution.failed" => {
                        last_terminal = Some("failed");
                        open_after_terminal = false;
                    }
                    "session.execution.interrupted" => {
                        last_terminal = Some("interrupted");
                        open_after_terminal = false;
                    }
                    _ => {}
                }
            }
            if events.len() < 1_000 {
                break;
            }
            after = last.seq;
        }
        Ok(match (last_terminal, open_after_terminal) {
            (Some(outcome), false) => ExecutionWindow::Settled(outcome),
            _ => ExecutionWindow::NeedsTerminal,
        })
    }
}
