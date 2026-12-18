//! `SessionUpdate` serializer for the SSE/event bus.

use serde_json::{Value, json};

use super::super::super::protocol::SessionUpdate;

pub(in super::super) fn serialize_session_update(update: &SessionUpdate) -> Option<Value> {
    let mut val = match update {
        SessionUpdate::UserMessageChunk(c) => json!({
            "sessionUpdate": "user_message_chunk",
            "messageId": c.message_id,
            "content": c.content,
        }),
        SessionUpdate::AgentMessageChunk(c) => json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": c.message_id,
            "content": c.content,
        }),
        SessionUpdate::AgentThoughtChunk(c) => json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": c.message_id,
            "content": c.content,
        }),
        SessionUpdate::ToolCall(t) => with_update_kind(serde_json::to_value(t).ok()?, "tool_call"),
        SessionUpdate::ToolCallUpdate(t) => {
            with_update_kind(serde_json::to_value(t).ok()?, "tool_call_update")
        }
        SessionUpdate::Usage(u) => with_update_kind(serde_json::to_value(u).ok()?, "usage_update"),
        SessionUpdate::Plan(v)
        | SessionUpdate::Notice(v)
        | SessionUpdate::AvailableCommands(v)
        | SessionUpdate::Mode(v)
        | SessionUpdate::ConfigOption(v)
        | SessionUpdate::Info(v)
        | SessionUpdate::Other(v) => v.clone(),
    };
    if let Some(obj) = val.as_object_mut()
        && obj.get("messageId").is_some_and(Value::is_null)
    {
        obj.remove("messageId");
    }
    Some(val)
}

fn with_update_kind(mut val: Value, kind: &str) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.insert("sessionUpdate".to_owned(), Value::String(kind.to_owned()));
    }
    val
}
