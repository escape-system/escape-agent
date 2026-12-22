//! Gemini Interactions API (`POST /interactions`) for official Paid Tier
//! access to the managed Antigravity agent (`antigravity-preview-09-2026`).
//!
//! Sends `store: false` by default when `LlmOptions::store` is `None` or
//! `Some(false)` so confidential codebases opt out of standard content logging
//! (`docs/30-tos-safe-harness.md`).

use serde_json::{Map, Value, json};

use super::gemini::map_usage;
use super::{
    WireRequest, apply_body_overlays, finish_event, json_error, normalize_document_part,
    normalize_finish, normalize_image_part, text_of,
};
use crate::error::LlmError;
use crate::event::{ContentPart, LlmEvent, LlmMessage, LlmRequest, Role, Usage};
use crate::sse::SseEvent;

pub(crate) fn request(request: &LlmRequest) -> Result<WireRequest, LlmError> {
    let model = &request.model;
    let mut input: Vec<Value> = Vec::new();
    for message in &request.messages {
        lower_interaction_message(message, &mut input)?;
    }

    let mut body = Map::new();
    body.insert("model".to_owned(), json!(model.model_id()));
    body.insert("input".to_owned(), Value::Array(input));
    body.insert("stream".to_owned(), json!(true));
    // Privacy default: opt out of 55-day API content storage unless explicitly requested.
    body.insert(
        "store".to_owned(),
        json!(request.options.store.unwrap_or(false)),
    );

    if !request.system.is_empty() {
        body.insert(
            "system_instruction".to_owned(),
            json!(request.system.join("\n")),
        );
    }
    if !request.tools.is_empty() {
        body.insert(
            "tools".to_owned(),
            Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema,
                        })
                    })
                    .collect(),
            ),
        );
    }
    let mut generation = Map::new();
    if let Some(max_tokens) = request.options.max_output_tokens {
        generation.insert("max_output_tokens".to_owned(), json!(max_tokens));
    }
    if model.model.capabilities.temperature != Some(false)
        && let Some(temperature) = request.options.temperature
    {
        generation.insert("temperature".to_owned(), json!(temperature));
    }
    if let Some(top_p) = request.options.top_p {
        generation.insert("top_p".to_owned(), json!(top_p));
    }
    if let Some(thinking) = model.settings().get("thinkingConfig") {
        let clamped =
            super::clamp_thinking_config(thinking, request.options.thinking_cap.as_deref());
        generation.insert("thinking_config".to_owned(), clamped);
    }
    if !generation.is_empty() {
        body.insert("generation_config".to_owned(), Value::Object(generation));
    }

    let mut body = Value::Object(body);
    apply_body_overlays(&mut body, model);

    Ok(WireRequest {
        path: "/interactions".to_owned(),
        body,
    })
}

fn lower_interaction_message(message: &LlmMessage, out: &mut Vec<Value>) -> Result<(), LlmError> {
    match message.role {
        Role::System => {
            out.push(json!({"role": "user", "content": [{"type": "text", "text": text_of(&message.content)}]}));
        }
        Role::User => {
            let mut parts = Vec::new();
            for part in &message.content {
                match part {
                    ContentPart::Text { text } => parts.push(json!({"type": "text", "text": text})),
                    ContentPart::Image { media_type, data } => {
                        let (canonical_mime, clean_data) = normalize_image_part(media_type, data)?;
                        parts.push(json!({
                            "type": "image",
                            "data": clean_data,
                            "mime_type": canonical_mime,
                        }));
                    }
                    ContentPart::Document {
                        media_type,
                        data,
                        filename,
                    } => {
                        let (canonical_mime, clean_data) =
                            normalize_document_part(media_type, data, filename.as_deref())?;
                        parts.push(json!({
                            "type": "document",
                            "data": clean_data,
                            "mime_type": canonical_mime,
                        }));
                    }
                    ContentPart::ToolCall { .. } | ContentPart::ToolResult { .. } => {}
                }
            }
            out.push(json!({"role": "user", "content": parts}));
        }
        Role::Assistant => {
            let mut parts = Vec::new();
            for part in &message.content {
                match part {
                    ContentPart::Text { text } => parts.push(json!({"type": "text", "text": text})),
                    ContentPart::ToolCall { id, name, input } => parts.push(json!({
                        "type": "function_call",
                        "id": id,
                        "name": name,
                        "arguments": input,
                    })),
                    ContentPart::Image { .. }
                    | ContentPart::Document { .. }
                    | ContentPart::ToolResult { .. } => {}
                }
            }
            out.push(json!({"role": "model", "content": parts}));
        }
        Role::Tool => {
            let mut parts = Vec::new();
            for part in &message.content {
                if let ContentPart::ToolResult {
                    tool_call_id,
                    name,
                    content,
                    is_error,
                } = part
                {
                    parts.push(json!({
                        "type": "function_result",
                        "call_id": tool_call_id,
                        "name": name,
                        "result": content,
                        "is_error": is_error,
                    }));
                }
            }
            out.push(json!({"role": "user", "content": parts}));
        }
    }
    Ok(())
}

fn usage_u64(usage: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|k| usage.get(*k).and_then(Value::as_u64))
}

/// Normalize Google Interactions API usage objects (`total_input_tokens`,
/// `total_output_tokens`, `total_cached_tokens`, `total_thought_tokens`,
/// `total_tokens`) while remaining backwards-compatible with standard
/// `usageMetadata` payloads.
fn map_interactions_usage(usage: &Value) -> Usage {
    if usage.get("promptTokenCount").is_some()
        || usage.get("candidatesTokenCount").is_some()
        || usage.get("totalTokenCount").is_some()
    {
        return map_usage(usage);
    }
    let input = usage_u64(usage, &["total_input_tokens", "input_tokens"]);
    let output = usage_u64(usage, &["total_output_tokens", "output_tokens"]);
    let cache_read = usage_u64(usage, &["total_cached_tokens", "cached_tokens"]);
    let reasoning = usage_u64(
        usage,
        &[
            "total_thought_tokens",
            "thought_tokens",
            "total_reasoning_tokens",
        ],
    );
    let total = usage_u64(usage, &["total_tokens"]);
    Usage {
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: input
            .map(|total_in| total_in.saturating_sub(cache_read.unwrap_or(0))),
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: None,
        reasoning_tokens: reasoning,
        total_tokens: total,
        cost: None,
        cost_details: None,
        requests: Some(1),
    }
}

/// Interactions API SSE stream state.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    text: String,
    text_started: bool,
    finish_reason: Option<String>,
    usage: Usage,
    tool_calls: u64,
    generated_tools: u64,
    pub(crate) done: bool,
}

impl Decoder {
    pub(crate) fn event(&mut self, event: &SseEvent) -> Vec<LlmEvent> {
        if self.done {
            return Vec::new();
        }
        let data = event.data.trim();
        if data.is_empty() || data == "null" || data == "[DONE]" || data == ": keepalive" {
            return Vec::new();
        }
        let value: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(error) => {
                return vec![LlmEvent::ProviderError {
                    message: format!("invalid Gemini Interactions stream event: {error}"),
                }];
            }
        };
        if let Some(message) = json_error(&value) {
            return vec![LlmEvent::ProviderError { message }];
        }
        if let Some(usage) = value
            .get("usageMetadata")
            .or_else(|| value.get("usage"))
            .or_else(|| value.pointer("/interaction/usage"))
        {
            self.usage = map_interactions_usage(usage);
        }
        if let Some(reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
        {
            self.done = true;
            return vec![LlmEvent::ProviderError {
                message: format!(
                    "policy_blocked: prompt blocked by Gemini safety filter ({reason})"
                ),
            }];
        }

        let event_type = value
            .get("event_type")
            .or_else(|| value.get("type"))
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or_default();

        let mut out = Vec::new();
        let delta = value.get("delta").unwrap_or(&value);
        let kind = delta
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if (event_type == "content.delta"
            || event_type == "step.delta"
            || kind == "text"
            || kind == "thought")
            && let Some(text) = delta.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            self.push_text_delta(delta, kind, text, &mut out);
        } else if kind == "function_call" || delta.get("functionCall").is_some() {
            self.push_tool_call(delta.get("functionCall").unwrap_or(delta), &mut out);
        }

        if let Some(reason) = value
            .get("finish_reason")
            .or_else(|| value.get("finishReason"))
            .or_else(|| value.pointer("/interaction/status"))
            .and_then(Value::as_str)
        {
            if matches!(
                reason,
                "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
            ) {
                self.done = true;
                return vec![LlmEvent::ProviderError {
                    message: format!("policy_blocked: candidate blocked ({reason})"),
                }];
            }
            self.finish_reason = Some(match reason {
                "completed" => "stop".to_owned(),
                other => other.to_owned(),
            });
        }
        if matches!(
            event_type,
            "interaction.complete" | "interaction.completed" | "done"
        ) {
            out.extend(self.finish());
        }
        out
    }

    fn push_text_delta(&mut self, delta: &Value, kind: &str, text: &str, out: &mut Vec<LlmEvent>) {
        if kind == "thought" || delta.get("thought").and_then(Value::as_bool) == Some(true) {
            out.push(LlmEvent::ReasoningDelta {
                delta: text.to_owned(),
            });
            return;
        }
        if !self.text_started {
            self.text_started = true;
            out.push(LlmEvent::TextStart);
        }
        self.text.push_str(text);
        out.push(LlmEvent::TextDelta {
            delta: text.to_owned(),
        });
    }

    fn push_tool_call(&mut self, call: &Value, out: &mut Vec<LlmEvent>) {
        let name = call
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_owned();
        let id = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map_or_else(
                || {
                    self.generated_tools += 1;
                    format!("tool_{}", self.generated_tools)
                },
                str::to_owned,
            );
        let input = call
            .get("arguments")
            .or_else(|| call.get("args"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let args = input.to_string();
        out.push(LlmEvent::ToolInputStart {
            id: id.clone(),
            name: name.clone(),
        });
        if !args.is_empty() && args != "{}" {
            out.push(LlmEvent::ToolInputDelta {
                id: id.clone(),
                delta: args.clone(),
            });
        }
        out.push(LlmEvent::ToolInputEnd {
            id: id.clone(),
            text: args,
        });
        out.push(LlmEvent::ToolCall { id, name, input });
        self.tool_calls += 1;
    }

    pub(crate) fn had_completion(&self) -> bool {
        self.done || self.finish_reason.is_some()
    }

    pub(crate) fn finish(&mut self) -> Vec<LlmEvent> {
        if self.done {
            return Vec::new();
        }
        self.done = true;
        let mut events = Vec::new();
        if self.text_started {
            events.push(LlmEvent::TextEnd {
                text: std::mem::take(&mut self.text),
            });
        }
        events.push(finish_event(
            normalize_finish(self.finish_reason.as_deref(), self.tool_calls > 0),
            std::mem::take(&mut self.usage),
        ));
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    #[test]
    fn interactions_normalizes_media_and_rejects_empty_image() {
        let mut out = Vec::new();
        let err = lower_interaction_message(
            &LlmMessage::new(Role::User, vec![ContentPart::image("image/png", " ")]),
            &mut out,
        )
        .unwrap_err();
        assert!(matches!(err, LlmError::InvalidRequest { .. }));

        let png_b64 = STANDARD.encode(b"\x89PNG\r\n\x1a\nint");
        lower_interaction_message(
            &LlmMessage::new(
                Role::User,
                vec![ContentPart::image(
                    "image/jpeg",
                    format!("DATA:image/jpeg;BASE64,\n{png_b64}"),
                )],
            ),
            &mut out,
        )
        .expect("normalized");
        assert_eq!(out[0]["content"][0]["mime_type"], "image/png");
        assert_eq!(out[0]["content"][0]["data"], png_b64);
    }
}
