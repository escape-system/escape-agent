use escape_types::StructuredError;
use serde_json::{Map, Value, json};

use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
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
        let now = escape_types::now_millis();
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
