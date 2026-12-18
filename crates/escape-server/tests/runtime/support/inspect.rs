use axum::body::Body;
use axum::body::to_bytes;
use axum::http::Request;
use escape_llm::{ContentPart, LlmMessage};
use serde_json::Value;
use tower::ServiceExt;

/// Whether any text part of `messages` contains `needle`.
pub(crate) fn requests_mention(messages: &[LlmMessage], needle: &str) -> bool {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(ContentPart::as_text)
        .any(|text| text.contains(needle))
}

pub(crate) fn assistants(messages: &[Value]) -> Vec<&Value> {
    messages
        .iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("assistant"))
        .collect()
}

pub(crate) fn user_texts(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("user"))
        .filter_map(|message| message.get("text").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

pub(crate) async fn execution_starts(app: &axum::Router, session: &str) -> usize {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/session/{session}/log?after=0"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 1 << 24).await.unwrap();
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| data.contains("\"session.execution.started\""))
        .count()
}

pub(crate) fn tool_states(message: &Value) -> Vec<&Value> {
    message["content"]
        .as_array()
        .expect("content")
        .iter()
        .filter(|part| part["type"] == "tool")
        .map(|part| &part["state"])
        .collect()
}
