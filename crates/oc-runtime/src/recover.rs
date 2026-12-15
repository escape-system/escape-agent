//! Boot recovery for executions interrupted by a process crash.
//!
//! Claims live in the actor map, so a new runtime starts with none. What can
//! survive is durable state: assistant messages with no completion stamp and
//! tool parts still `streaming`/`running`. Both are repaired before any event is
//! published, then sessions with deliverable inbox rows are woken with at most
//! eight concurrent notifications.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use oc_types::message::ToolContent;
use oc_types::payload::{CompactionTrigger, SessionCompactionFailed, SessionExecutionInterrupted};
use oc_types::{InterruptReason, MessageId, StructuredError};
use serde_json::{Map, Value, json};

use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    #[allow(clippy::too_many_lines)] // boot repair: rows + terminals + settle + wake
    pub(crate) async fn recover(&self) -> Result<Vec<(String, Option<String>)>, RuntimeError> {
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
                                oc_types::now_millis(),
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
                                oc_types::now_millis(),
                                outcome,
                                reason,
                            )
                            .await?;
                    }
                    ExecutionWindow::Settled(_) => {}
                }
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

        let mut wake = Vec::new();
        for session in &sessions {
            let Some(id) = session.get("id").and_then(Value::as_str) else {
                continue;
            };
            if self.next_deliverable(id).await?.is_some() {
                wake.push(id.to_owned());
            }
        }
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
        Ok(resume_candidates)
    }

    /// Delivers one failed `<subagent>` envelope to the parent of a child whose
    /// turn was repaired by boot recovery.
    ///
    /// The old process owned the completion watcher; after a crash nothing
    /// would ever settle the child. The delivery is keyed by the child id in
    /// the parent transcript and pending inbox, so repeated restarts cannot
    /// duplicate it.
    async fn settle_recovered_child(&self, child: &str) -> Result<(), RuntimeError> {
        let Some(node) = self.inner.config.store.session_node(child).await? else {
            return Ok(());
        };
        let child_info = self.inner.config.store.get_session(child).await?;
        let coordinator = child_info
            .as_ref()
            .and_then(|session| session.pointer("/metadata/coordinatorID"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let Some(parent) = coordinator
            .or_else(|| node.peer_id.clone())
            .or_else(|| node.parent_id.clone())
        else {
            return Ok(());
        };
        let parent_messages = self.list_all_messages(&parent).await?;
        let mut offered = false;
        let mut agent = node.agent.clone();
        let mut description = "recovered subagent".to_owned();
        for message in &parent_messages {
            if message.get("type").and_then(Value::as_str) == Some("synthetic") {
                let text = message
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.contains(&format!("sessionID=\"{child}\"")) {
                    return Ok(());
                }
                if message.pointer("/metadata/childID").and_then(Value::as_str) == Some(child) {
                    return Ok(());
                }
            }
            for part in message
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if part.get("type").and_then(Value::as_str) != Some("tool")
                    || part.get("name").and_then(Value::as_str) != Some("subagent")
                {
                    continue;
                }
                if !is_detached_running_subagent(part, child) {
                    continue;
                }
                let input = part.pointer("/state/input");
                offered = true;
                if let Some(value) = input
                    .and_then(|value| value.get("agent"))
                    .and_then(Value::as_str)
                {
                    agent = value.to_owned();
                }
                if let Some(value) = input
                    .and_then(|value| value.get("description"))
                    .and_then(Value::as_str)
                    && !value.trim().is_empty()
                {
                    description = value.to_owned();
                }
            }
        }
        if !offered {
            return Ok(());
        }
        for item in self.inner.config.store.list_inbox(&parent).await? {
            if item
                .pointer("/payload/metadata/childID")
                .and_then(Value::as_str)
                == Some(child)
                || item
                    .pointer("/payload/text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.contains(&format!("sessionID=\"{child}\"")))
            {
                return Ok(());
            }
        }
        let outcome = self
            .recovered_child_delivery(child, child_info.as_ref())
            .await?;
        crate::subagent::deliver_subagent_result(
            self,
            &parent,
            child,
            &agent,
            &description,
            outcome,
        )
        .await;
        Ok(())
    }

    async fn recovered_child_delivery(
        &self,
        child: &str,
        child_info: Option<&Value>,
    ) -> Result<(String, String, Option<String>), RuntimeError> {
        let child_idle_reason = child_info
            .and_then(|s| s.get("idleReason"))
            .and_then(Value::as_str);
        Ok(match self.recovered_child_outcome(child).await? {
            Some(settled) if settled.state == "completed" => {
                let text = if settled.text.trim().is_empty() {
                    "subagent completed".to_owned()
                } else {
                    settled.text
                };
                ("completed".to_owned(), text, None)
            }
            Some(settled) if settled.state == "failed" => {
                let text = if settled.text.trim().is_empty() {
                    "The subagent failed before completing.".to_owned()
                } else {
                    settled.text
                };
                (
                    "failed".to_owned(),
                    text,
                    Some("subagent failed before server restart".to_owned()),
                )
            }
            Some(settled) if settled.state == "cancelled" && child_idle_reason == Some("user") => {
                let text = if settled.text.trim().is_empty() {
                    "The subagent was cancelled by user.".to_owned()
                } else {
                    settled.text
                };
                (
                    "cancelled".to_owned(),
                    text,
                    Some("cancelled by user".to_owned()),
                )
            }
            _ => (
                "failed".to_owned(),
                "The server restarted before this subagent completed.".to_owned(),
                Some("server restarted before this subagent completed".to_owned()),
            ),
        })
    }
}

fn message_id(message: &Value) -> &str {
    message
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Child session id recorded on a `subagent` tool part.
///
/// The live executor writes `sessionID` into the running state's metadata
/// (`subagent/spawn.rs` progress report and `subagent/wait.rs`
/// `finish_foreground`); continuing an existing child also carries it in the
/// input.
fn subagent_child(part: &Value) -> Option<&str> {
    part.pointer("/state/metadata/sessionID")
        .and_then(Value::as_str)
        .or_else(|| {
            part.pointer("/state/input/sessionID")
                .and_then(Value::as_str)
        })
}

fn body(mut message: Value) -> Value {
    if let Some(object) = message.as_object_mut() {
        object.remove("id");
        object.remove("sessionID");
        object.remove("type");
    }
    message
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

fn is_detached_running_subagent(part: &Value, child: &str) -> bool {
    if part.pointer("/state/status").and_then(Value::as_str) != Some("completed") {
        return false;
    }
    let input = part.pointer("/state/input");
    let direct_target = input
        .and_then(|value| value.get("sessionID"))
        .and_then(Value::as_str)
        .or_else(|| {
            part.pointer("/state/metadata/sessionID")
                .and_then(Value::as_str)
        });
    if direct_target == Some(child) {
        return part
            .pointer("/state/metadata/status")
            .and_then(Value::as_str)
            == Some("running")
            || input
                .and_then(|value| value.get("background"))
                .and_then(Value::as_bool)
                == Some(true);
    }
    part.pointer("/state/metadata/sessions")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.get("sessionID").and_then(Value::as_str) == Some(child)
                    && entry.get("status").and_then(Value::as_str) == Some("running")
            })
        })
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

    /// Repairs one assistant message, reporting a settled child's real outcome
    /// for an in-flight `subagent` tool part instead of a blanket abort error.
    pub(crate) async fn repair_assistant(
        &self,
        message: &Value,
    ) -> Result<Option<Value>, RuntimeError> {
        let mut body = body(message.clone());
        let Some(object) = body.as_object_mut() else {
            return Ok(None);
        };
        let now = oc_types::now_millis();
        let incomplete = object
            .get("time")
            .and_then(|time| time.get("completed"))
            .is_none();
        let mut repaired = false;

        if let Some(content) = object.get_mut("content").and_then(Value::as_array_mut) {
            for part in content {
                if part.get("type").and_then(Value::as_str) != Some("tool") {
                    continue;
                }
                let status = part.pointer("/state/status").and_then(Value::as_str);
                if !matches!(status, Some("streaming" | "running")) {
                    continue;
                }
                let input = part
                    .pointer("/state/input")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_else(Map::new);
                let child = (part.get("name").and_then(Value::as_str) == Some("subagent"))
                    .then(|| subagent_child(part).map(str::to_owned))
                    .flatten();
                let settled = match child.as_deref() {
                    Some(child) => self.recovered_child_outcome(child).await?,
                    None => None,
                };
                let repaired_state = match settled {
                    Some(settled) => {
                        let parent_id = message
                            .get("sessionID")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let limit =
                            crate::subagent::settings::settings_for_session(self, parent_id)
                                .await
                                .report_char_limit;
                        settled.into_state(child.as_deref().unwrap_or_default(), &input, limit)
                    }
                    None => tool_error_state(&input),
                };
                if let Some(state) = part.get_mut("state") {
                    *state = repaired_state;
                }
                if let Some(time) = part.get_mut("time").and_then(Value::as_object_mut) {
                    time.insert("completed".to_owned(), Value::from(now));
                }
                repaired = true;
            }
        }

        if incomplete {
            let time = object
                .entry("time")
                .or_insert_with(|| json!({ "created": now }));
            if let Some(time) = time.as_object_mut() {
                time.insert("completed".to_owned(), Value::from(now));
            }
            object.insert("finish".to_owned(), Value::String("error".to_owned()));
            object.insert(
                "error".to_owned(),
                serde_json::to_value(StructuredError::new(
                    "MessageAbortedError",
                    "The server restarted before this step completed (STEP_INTERRUPTED).",
                ))
                .expect("structured error is serializable"),
            );
            repaired = true;
        }
        Ok(repaired.then_some(body))
    }

    /// The child's durable terminal state, when it has one.
    ///
    /// The session row is authoritative, exactly as in
    /// `subagent/protocol.rs::child_state` (A3): no row outcome means the child
    /// never settled, and recovery must not invent one.
    async fn recovered_child_outcome(
        &self,
        child: &str,
    ) -> Result<Option<RecoveredChild>, RuntimeError> {
        let Some(session) = self.inner.config.store.get_session(child).await? else {
            return Ok(None);
        };
        let state = match session.get("outcome").and_then(Value::as_str) {
            // A step-limited child did answer; the budget ended it, not a
            // failure. Recovery reports it as completed, as `child_state` does.
            Some("succeeded" | "step_limit") => "completed",
            Some("failed") => "failed",
            Some("interrupted") => "cancelled",
            _ => return Ok(None),
        };
        let messages = self.list_all_messages(child).await?;
        Ok(Some(RecoveredChild {
            state,
            text: final_assistant_text(&messages),
        }))
    }
}

/// A child whose last turn settled, as recovered from durable rows.
struct RecoveredChild {
    state: &'static str,
    text: String,
}

impl RecoveredChild {
    fn into_state(self, child: &str, input: &Map<String, Value>, limit: usize) -> Value {
        let text = if self.text.trim().is_empty() {
            format!("subagent {}", self.state)
        } else {
            self.text
        };
        let envelope = envelope(self.state, child, &text, limit);
        if self.state == "completed" {
            let content = ToolContent::Text { text: envelope };
            json!({
                "status": "completed",
                "input": input,
                "content": [content],
                "metadata": { "sessionID": child, "status": self.state }
            })
        } else {
            json!({
                "status": "error",
                "input": input,
                "error": { "type": "ToolError", "message": envelope },
                "metadata": { "sessionID": child, "status": self.state }
            })
        }
    }
}

/// `<subagent>` envelope, matching `subagent/protocol.rs::envelope`.
fn envelope(state: &str, child: &str, text: &str, limit: usize) -> String {
    crate::subagent::protocol::envelope(state, child, None, text, limit)
}

fn final_assistant_text(messages: &[Value]) -> String {
    for message in messages.iter().rev() {
        if message.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let text = message
            .get("content")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| match part.get("type").and_then(Value::as_str) {
                        Some("text") => part.get("text").and_then(Value::as_str),
                        _ => None,
                    })
                    .filter(|text| !text.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if !text.trim().is_empty() {
            return text;
        }
    }
    String::new()
}

fn tool_error_state(input: &Map<String, Value>) -> Value {
    json!({
        "status": "error",
        "input": input,
        "error": {
            "type": "ToolAbortedError",
            "message": "Tool execution was cancelled by the restart."
        }
    })
}

pub(crate) fn repair_compaction(message: &Value) -> Option<Value> {
    if message.get("status").and_then(Value::as_str) != Some("running") {
        return None;
    }
    let mut body = body(message.clone());
    let object = body.as_object_mut()?;
    object.insert("status".to_owned(), Value::String("failed".to_owned()));
    object.insert(
        "error".to_owned(),
        serde_json::to_value(StructuredError::new(
            "CompactionAbortedError",
            "The server restarted while compaction was running.",
        ))
        .expect("structured error is serializable"),
    );
    Some(body)
}
