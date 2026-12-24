use escape_types::message::ToolContent;
use serde_json::{Map, Value, json};

use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    /// Delivers one failed `<subagent>` envelope to the parent of a child whose
    /// turn was repaired by boot recovery.
    ///
    /// The old process owned the completion watcher; after a crash nothing
    /// would ever settle the child. The delivery is keyed by the child id in
    /// the parent transcript and pending inbox, so repeated restarts cannot
    /// duplicate it.
    pub(super) async fn settle_recovered_child(&self, child: &str) -> Result<(), RuntimeError> {
        if escape_types::is_automation_run_session(child) {
            return Ok(());
        }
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
        let mut delivered_after_offer = false;
        let mut agent = node.agent.clone();
        let mut description = "recovered subagent".to_owned();
        for message in &parent_messages {
            if message.get("type").and_then(Value::as_str) == Some("synthetic") {
                let text = message
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if text.contains(&format!("sessionID=\"{child}\""))
                    || message.pointer("/metadata/childID").and_then(Value::as_str) == Some(child)
                {
                    delivered_after_offer = true;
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
                delivered_after_offer = false;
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
        if !offered || delivered_after_offer {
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
            Some(settled)
                if settled.state == "cancelled"
                    && matches!(child_idle_reason, Some("user" | "update")) =>
            {
                let (text, reason) = if child_idle_reason == Some("update") {
                    (
                        "The server restarted for an update before this subagent completed."
                            .to_owned(),
                        "interrupted by planned update".to_owned(),
                    )
                } else if settled.text.trim().is_empty() {
                    (
                        "The subagent was cancelled by user.".to_owned(),
                        "cancelled by user".to_owned(),
                    )
                } else {
                    (settled.text, "cancelled by user".to_owned())
                };
                ("cancelled".to_owned(), text, Some(reason))
            }
            _ => (
                "failed".to_owned(),
                "The server restarted before this subagent completed.".to_owned(),
                Some("server restarted before this subagent completed".to_owned()),
            ),
        })
    }

    /// The child's durable terminal state, when it has one.
    ///
    /// The session row is authoritative, exactly as in
    /// `subagent/protocol.rs::child_state` (A3): no row outcome means the child
    /// never settled, and recovery must not invent one.
    pub(super) async fn recovered_child_outcome(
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

/// A child whose last turn settled, as recovered from durable rows.
pub(super) struct RecoveredChild {
    state: &'static str,
    text: String,
}

impl RecoveredChild {
    pub(super) fn into_state(self, child: &str, input: &Map<String, Value>, limit: usize) -> Value {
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
