use escape_store::{NewMessage, StoreError};
use escape_tools::ToolError;
use escape_types::{MessageId, now_millis};
use serde_json::{Value, json};

use crate::runtime::Runtime;

pub(super) async fn session_root(runtime: &Runtime, session: &str) -> Result<String, ToolError> {
    runtime
        .inner
        .config
        .store
        .session_node(session)
        .await
        .map_err(|error| store_error(&error))?
        .map(|node| node.root_id)
        .ok_or_else(|| ToolError::new(format!("session {session} is not registered")))
}

pub(super) async fn load_goal(runtime: &Runtime, root: &str) -> Result<Value, ToolError> {
    runtime
        .inner
        .config
        .store
        .get_goal(root)
        .await
        .map_err(|error| store_error(&error))?
        .ok_or_else(|| ToolError::new(format!("no goal is set for root session {root}")))
}

/// Goal notes are synthetic messages: the goal row has no free-text column,
/// and messages keep the note in the transcript the model already reads.
pub(super) async fn record_note(
    runtime: &Runtime,
    session: &str,
    goal: &str,
    notes: &[String],
) -> Result<(), StoreError> {
    let created = now_millis();
    runtime
        .inner
        .config
        .store
        .append_message(NewMessage {
            id: MessageId::new().into_inner(),
            session_id: session.to_owned(),
            kind: "synthetic".to_owned(),
            data: json!({
                "text": notes.join("\n"),
                "description": "goal update",
                "metadata": { "goalID": goal, "source": "goal" }
            }),
            time_created: created,
        })
        .await?;
    Ok(())
}

pub(super) fn store_error(error: &StoreError) -> ToolError {
    ToolError::new(error.to_string())
}

pub(super) fn is_terminal(status: &str) -> bool {
    matches!(status, "done" | "failed" | "cancelled")
}

pub(super) fn required_str(input: &Value, key: &str) -> Result<String, ToolError> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ToolError::new(format!("`{key}` is required and must be non-empty")))
}

pub(super) fn optional_str(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(super) fn required_string_list(input: &Value, key: &str) -> Result<Vec<String>, ToolError> {
    let values = input
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::new(format!("`{key}` is required and must be an array")))?;
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        let item = value
            .as_str()
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .ok_or_else(|| ToolError::new(format!("`{key}` entries must be non-empty strings")))?;
        out.push(item.to_owned());
    }
    Ok(out)
}

pub(super) fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}
