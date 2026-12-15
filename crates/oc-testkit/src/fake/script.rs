use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde_json::{Value, json};

use super::bodies::{
    anthropic_text_body, anthropic_tool_body, envelope, frame, gemini_text_body, gemini_tool_body,
    named_frame, text_body, tool_body,
};
use super::{FakeState, Script, WireProtocol};

pub(super) async fn openai_chat(
    State(state): State<Arc<FakeState>>,
    Json(body): Json<Value>,
) -> Response {
    dispatch(&state, WireProtocol::OpenAi, &body)
}

pub(super) async fn anthropic_messages(
    State(state): State<Arc<FakeState>>,
    Json(body): Json<Value>,
) -> Response {
    dispatch(&state, WireProtocol::Anthropic, &body)
}

pub(super) async fn gemini_generate(
    State(state): State<Arc<FakeState>>,
    Json(body): Json<Value>,
) -> Response {
    dispatch(&state, WireProtocol::Gemini, &body)
}

fn dispatch(state: &FakeState, protocol: WireProtocol, body: &Value) -> Response {
    state
        .requests
        .lock()
        .expect("fake requests")
        .push(body.clone());
    let hit = state.hits.fetch_add(1, Ordering::SeqCst);
    render_script(&state.script, protocol, body, hit)
}

fn render_script(script: &Script, protocol: WireProtocol, body: &Value, hit: usize) -> Response {
    match script {
        Script::Text(text) => sse_response(text_body_for(protocol, text)),
        Script::ToolThenText {
            tool,
            arguments,
            text,
        } => {
            if has_tool_result(protocol, body) {
                sse_response(text_body_for(protocol, text))
            } else {
                sse_response(tool_body_for(protocol, tool, arguments))
            }
        }
        Script::PrematureEof => sse_response(premature_eof_body_for(protocol)),
        Script::RetryAfterOnce {
            status,
            retry_after_secs,
            then,
        } => {
            if hit == 0 {
                let code = StatusCode::from_u16(*status).unwrap_or(StatusCode::TOO_MANY_REQUESTS);
                (
                    code,
                    [(header::RETRY_AFTER, retry_after_secs.to_string())],
                    Json(json!({"error": {"message": "scripted rate limit"}})),
                )
                    .into_response()
            } else {
                render_script(then, protocol, body, hit)
            }
        }
        Script::Error(status) => {
            let status = StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_REQUEST);
            (
                status,
                Json(json!({"error": {"message": "scripted provider error"}})),
            )
                .into_response()
        }
        Script::Stall => {
            let body = Body::from_stream(stream::pending::<Result<&'static [u8], Infallible>>());
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(body)
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

fn has_tool_result(protocol: WireProtocol, body: &Value) -> bool {
    match protocol {
        WireProtocol::OpenAi => {
            body.get("messages")
                .and_then(Value::as_array)
                .is_some_and(|messages| {
                    messages
                        .iter()
                        .any(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
                })
        }
        WireProtocol::Anthropic => {
            body.get("messages")
                .and_then(Value::as_array)
                .is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message
                            .get("content")
                            .and_then(Value::as_array)
                            .is_some_and(|blocks| {
                                blocks.iter().any(|block| {
                                    block.get("type").and_then(Value::as_str) == Some("tool_result")
                                })
                            })
                    })
                })
        }
        WireProtocol::Gemini => {
            body.get("contents")
                .and_then(Value::as_array)
                .is_some_and(|contents| {
                    contents.iter().any(|item| {
                        item.get("parts")
                            .and_then(Value::as_array)
                            .is_some_and(|parts| {
                                parts
                                    .iter()
                                    .any(|part| part.get("functionResponse").is_some())
                            })
                    })
                })
        }
    }
}

fn text_body_for(protocol: WireProtocol, text: &str) -> String {
    match protocol {
        WireProtocol::OpenAi => text_body(text),
        WireProtocol::Anthropic => anthropic_text_body(text),
        WireProtocol::Gemini => gemini_text_body(text),
    }
}

fn tool_body_for(protocol: WireProtocol, tool: &str, arguments: &Value) -> String {
    match protocol {
        WireProtocol::OpenAi => tool_body(tool, arguments),
        WireProtocol::Anthropic => anthropic_tool_body(tool, arguments),
        WireProtocol::Gemini => gemini_tool_body(tool, arguments),
    }
}

fn premature_eof_body_for(protocol: WireProtocol) -> String {
    match protocol {
        WireProtocol::OpenAi => frame(&envelope(&json!({"content": "partial"}), None)),
        WireProtocol::Anthropic => [
            named_frame(
                "message_start",
                &json!({
                    "type": "message_start",
                    "message": {
                        "id": "msg_fake_1",
                        "type": "message",
                        "role": "assistant",
                        "content": [],
                        "model": "model",
                        "usage": {"input_tokens": 10, "output_tokens": 0},
                    }
                }),
            ),
            named_frame(
                "content_block_start",
                &json!({
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {"type": "text", "text": ""},
                }),
            ),
            named_frame(
                "content_block_delta",
                &json!({
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "text_delta", "text": "partial"},
                }),
            ),
        ]
        .concat(),
        WireProtocol::Gemini => frame(&json!({
            "candidates": [{"content": {"parts": [{"text": "partial"}]}}],
        })),
    }
}

fn sse_response(body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}
