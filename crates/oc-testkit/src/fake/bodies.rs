use serde_json::{Value, json};

fn usage() -> Value {
    json!({
        "prompt_tokens": 10,
        "completion_tokens": 5,
        "total_tokens": 15,
    })
}

pub(super) fn envelope(delta: &Value, finish_reason: Option<&str>) -> Value {
    json!({
        "id": "chatcmpl-fake",
        "object": "chat.completion.chunk",
        "created": 1_700_000_000_u64,
        "model": "model",
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason,
        }],
    })
}

pub(super) fn frame(value: &Value) -> String {
    format!("data: {value}\n\n")
}

pub(super) fn named_frame(event: &str, value: &Value) -> String {
    format!("event: {event}\ndata: {value}\n\n")
}

fn split_half(text: &str) -> (&str, &str) {
    let split = text
        .char_indices()
        .nth(text.chars().count() / 2)
        .map_or(text.len(), |(index, _)| index);
    text.split_at(split)
}

pub(super) fn text_body(text: &str) -> String {
    let mut chunks = Vec::new();
    chunks.push(frame(&envelope(&json!({"role": "assistant"}), None)));
    let (first, second) = split_half(text);
    for part in [first, second] {
        if !part.is_empty() {
            chunks.push(frame(&envelope(&json!({"content": part}), None)));
        }
    }
    let mut final_chunk = envelope(&Value::Object(serde_json::Map::new()), Some("stop"));
    final_chunk["usage"] = usage();
    chunks.push(frame(&final_chunk));
    chunks.push("data: [DONE]\n\n".to_owned());
    chunks.concat()
}

pub(super) fn tool_body(tool: &str, arguments: &Value) -> String {
    let call = json!({
        "index": 0,
        "id": "call_fake_1",
        "type": "function",
        "function": {
            "name": tool,
            "arguments": arguments.to_string(),
        },
    });
    let mut chunks = Vec::new();
    chunks.push(frame(&envelope(&json!({"role": "assistant"}), None)));
    chunks.push(frame(&envelope(&json!({"tool_calls": [call]}), None)));
    let mut final_chunk = envelope(&Value::Object(serde_json::Map::new()), Some("tool_calls"));
    final_chunk["usage"] = usage();
    chunks.push(frame(&final_chunk));
    chunks.push("data: [DONE]\n\n".to_owned());
    chunks.concat()
}

fn anthropic_message_start() -> String {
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
    )
}

pub(super) fn anthropic_text_body(text: &str) -> String {
    let mut chunks = vec![
        anthropic_message_start(),
        named_frame(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""},
            }),
        ),
    ];
    let (first, second) = split_half(text);
    for part in [first, second] {
        if !part.is_empty() {
            chunks.push(named_frame(
                "content_block_delta",
                &json!({
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "text_delta", "text": part},
                }),
            ));
        }
    }
    chunks.push(named_frame(
        "content_block_stop",
        &json!({"type": "content_block_stop", "index": 0}),
    ));
    chunks.push(named_frame(
        "message_delta",
        &json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 5},
        }),
    ));
    chunks.push(named_frame(
        "message_stop",
        &json!({"type": "message_stop"}),
    ));
    chunks.concat()
}

pub(super) fn anthropic_tool_body(tool: &str, arguments: &Value) -> String {
    [
        anthropic_message_start(),
        named_frame(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {
                    "type": "tool_use",
                    "id": "call_fake_1",
                    "name": tool,
                    "input": {},
                },
            }),
        ),
        named_frame(
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": arguments.to_string(),
                },
            }),
        ),
        named_frame(
            "content_block_stop",
            &json!({"type": "content_block_stop", "index": 0}),
        ),
        named_frame(
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {"stop_reason": "tool_use"},
                "usage": {"output_tokens": 5},
            }),
        ),
        named_frame("message_stop", &json!({"type": "message_stop"})),
    ]
    .concat()
}

pub(super) fn gemini_text_body(text: &str) -> String {
    let mut chunks = Vec::new();
    let (first, second) = split_half(text);
    for part in [first, second] {
        if !part.is_empty() {
            chunks.push(frame(&json!({
                "candidates": [{"content": {"parts": [{"text": part}]}}],
            })));
        }
    }
    chunks.push(frame(&json!({
        "candidates": [{"content": {"parts": []}, "finishReason": "STOP"}],
        "usageMetadata": {
            "promptTokenCount": 10,
            "candidatesTokenCount": 5,
            "totalTokenCount": 15,
        },
    })));
    chunks.concat()
}

pub(super) fn gemini_tool_body(tool: &str, arguments: &Value) -> String {
    frame(&json!({
        "candidates": [{
            "content": {
                "parts": [{
                    "functionCall": {
                        "id": "call_fake_1",
                        "name": tool,
                        "args": arguments,
                    }
                }]
            },
            "finishReason": "STOP",
        }],
        "usageMetadata": {
            "promptTokenCount": 10,
            "candidatesTokenCount": 5,
            "totalTokenCount": 15,
        },
    }))
}
