//! Provider wire protocols: request construction and stream decoding.

pub(crate) mod anthropic;
pub mod cache;
pub(crate) mod gemini;
pub(crate) mod interactions;
pub(crate) mod openai;
pub(crate) mod responses;

use serde_json::{Map, Value};

use crate::catalog::{Protocol, ResolvedModel};
use crate::error::LlmError;
use crate::event::{ContentPart, LlmEvent, LlmRequest, Usage};
use crate::sse::SseEvent;

/// A provider request body plus the path relative to its base URL.
#[derive(Debug)]
pub(crate) struct WireRequest {
    pub path: String,
    pub body: Value,
}

/// Build the native request for a protocol.
pub(crate) fn build(request: &LlmRequest, protocol: Protocol) -> Result<WireRequest, LlmError> {
    match protocol {
        Protocol::OpenAiChat => openai::request(request),
        Protocol::OpenAiResponses => responses::request(request),
        Protocol::AnthropicMessages => anthropic::request(request),
        Protocol::Gemini => gemini::request(request),
        Protocol::GeminiInteractions => interactions::request(request),
        Protocol::Unsupported => Err(LlmError::UnsupportedProtocol {
            provider: request.model.provider.id.clone(),
            model: request.model.model.id.clone(),
            protocol: "selected".to_string(),
        }),
    }
}

/// One protocol-specific streaming decoder.
#[derive(Debug)]
pub(crate) enum Decoder {
    OpenAi(openai::Decoder),
    OpenAiResponses(responses::Decoder),
    Anthropic(anthropic::Decoder),
    Gemini(gemini::Decoder),
    GeminiInteractions(interactions::Decoder),
}

impl Decoder {
    pub(crate) fn new(protocol: Protocol) -> Self {
        match protocol {
            Protocol::OpenAiChat | Protocol::Unsupported => {
                Decoder::OpenAi(openai::Decoder::default())
            }
            Protocol::OpenAiResponses => Decoder::OpenAiResponses(responses::Decoder::default()),
            Protocol::AnthropicMessages => Decoder::Anthropic(anthropic::Decoder::default()),
            Protocol::Gemini => Decoder::Gemini(gemini::Decoder::default()),
            Protocol::GeminiInteractions => {
                Decoder::GeminiInteractions(interactions::Decoder::default())
            }
        }
    }

    pub(crate) fn event(&mut self, event: &SseEvent) -> Vec<LlmEvent> {
        match self {
            Decoder::OpenAi(decoder) => decoder.event(event),
            Decoder::OpenAiResponses(decoder) => decoder.event(event),
            Decoder::Anthropic(decoder) => decoder.event(event),
            Decoder::Gemini(decoder) => decoder.event(event),
            Decoder::GeminiInteractions(decoder) => decoder.event(event),
        }
    }

    pub(crate) fn finish(&mut self) -> Vec<LlmEvent> {
        match self {
            Decoder::OpenAi(decoder) => decoder.finish(),
            Decoder::OpenAiResponses(decoder) => decoder.finish(),
            Decoder::Anthropic(decoder) => decoder.finish(),
            Decoder::Gemini(decoder) => decoder.finish(),
            Decoder::GeminiInteractions(decoder) => decoder.finish(),
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        match self {
            Decoder::OpenAi(decoder) => decoder.done,
            Decoder::OpenAiResponses(decoder) => decoder.done,
            Decoder::Anthropic(decoder) => decoder.done,
            Decoder::Gemini(decoder) => decoder.done,
            Decoder::GeminiInteractions(decoder) => decoder.done,
        }
    }

    pub(crate) fn had_completion(&self) -> bool {
        match self {
            Decoder::OpenAi(decoder) => decoder.had_completion(),
            Decoder::OpenAiResponses(decoder) => decoder.had_completion(),
            Decoder::Anthropic(decoder) => decoder.had_completion(),
            Decoder::Gemini(decoder) => decoder.had_completion(),
            Decoder::GeminiInteractions(decoder) => decoder.had_completion(),
        }
    }

    pub(crate) fn response_model(&self) -> Option<&str> {
        match self {
            Decoder::OpenAi(decoder) => decoder.response_model(),
            Decoder::OpenAiResponses(decoder) => decoder.response_model(),
            Decoder::Anthropic(decoder) => decoder.response_model(),
            Decoder::Gemini(_) | Decoder::GeminiInteractions(_) => None,
        }
    }
}

/// Clamp `thinkingConfig.thinkingLevel` to at most `cap` (`low < medium < high < xhigh`).
pub(crate) fn clamp_thinking_config(raw: &Value, cap: Option<&str>) -> Value {
    let Some(cap) = cap.map(str::trim).filter(|s| !s.is_empty()) else {
        return raw.clone();
    };
    let Some(mut obj) = raw.as_object().cloned() else {
        return raw.clone();
    };
    if let Some(level) = obj.get("thinkingLevel").and_then(Value::as_str) {
        let clamped = clamp_thinking_level_str(level, cap);
        obj.insert("thinkingLevel".to_owned(), Value::String(clamped));
    }
    Value::Object(obj)
}

pub(crate) fn thinking_level_rank(level: &str) -> u8 {
    match level.trim().to_ascii_lowercase().as_str() {
        "none" | "minimal" => 0,
        "low" => 1,
        "medium" => 2,
        "xhigh" | "max" => 4,
        _ => 3,
    }
}

pub(crate) fn clamp_thinking_level_str(requested: &str, cap: &str) -> String {
    if thinking_level_rank(requested) <= thinking_level_rank(cap) {
        requested.to_owned()
    } else {
        cap.to_ascii_lowercase()
    }
}

/// A partially received tool call.
#[derive(Debug, Default)]
pub(crate) struct ToolAcc {
    pub id: String,
    pub name: String,
    pub args: String,
    pub started: bool,
}

impl ToolAcc {
    pub(crate) fn ready(&self) -> bool {
        !self.id.is_empty() && !self.name.is_empty()
    }

    /// Emit start (when identity is known), any accumulated argument prefix, and
    /// the final call. Used for protocols that may stream arguments.
    pub(crate) fn start_events(&mut self) -> Vec<LlmEvent> {
        if self.started || !self.ready() {
            return Vec::new();
        }
        self.started = true;
        let mut events = vec![LlmEvent::ToolInputStart {
            id: self.id.clone(),
            name: self.name.clone(),
        }];
        if !self.args.is_empty() {
            events.push(LlmEvent::ToolInputDelta {
                id: self.id.clone(),
                delta: self.args.clone(),
            });
        }
        events
    }

    pub(crate) fn close_events(mut self) -> Vec<LlmEvent> {
        let mut events = self.start_events();
        if !self.ready() {
            events.push(LlmEvent::ProviderError {
                message: "tool call stream ended without an id or name".to_string(),
            });
            return events;
        }
        let input = parse_tool_input(&self.args, &mut events);
        events.push(LlmEvent::ToolInputEnd {
            id: self.id.clone(),
            text: self.args.clone(),
        });
        events.push(LlmEvent::ToolCall {
            id: self.id,
            name: self.name,
            input,
        });
        events
    }
}

pub(crate) fn parse_tool_input(raw: &str, _events: &mut Vec<LlmEvent>) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Value::Object(Map::new());
    }
    if let Ok(value) = serde_json::from_str(trimmed) {
        return value;
    }
    if let Some(repaired) = repair_unquoted_expectation(trimmed)
        && let Ok(value) = serde_json::from_str(&repaired)
    {
        return value;
    }
    // Keep the raw payload as a string so the runtime tool dispatcher can
    // report an `InvalidToolArgumentsError` on the tool call itself instead of
    // aborting the entire session turn with a fatal `ProviderError`.
    Value::String(trimmed.to_string())
}

fn repair_unquoted_expectation(raw: &str) -> Option<String> {
    let key = "\"expectation\"";
    let key_pos = raw.find(key)?;
    let after_key = &raw[key_pos + key.len()..];
    let colon_offset = after_key.find(':')?;
    let value_start = key_pos + key.len() + colon_offset + 1;
    let rest = &raw[value_start..];
    let trimmed_rest = rest.trim_start();
    let ws_len = rest.len() - trimmed_rest.len();
    let first = trimmed_rest.chars().next()?;
    if matches!(first, '{' | '"' | '[') {
        return None;
    }
    let end_rel = trimmed_rest
        .find(", \"")
        .or_else(|| trimmed_rest.find(",\""))
        .or_else(|| trimmed_rest.rfind('}'))?;
    let unquoted = trimmed_rest[..end_rel].trim();
    let quoted = serde_json::to_string(unquoted).ok()?;
    let mut out = String::with_capacity(raw.len() + 4);
    out.push_str(&raw[..value_start + ws_len]);
    out.push_str(&quoted);
    out.push_str(&trimmed_rest[end_rel..]);
    Some(out)
}

pub(crate) fn data_url(media_type: &str, data: &str) -> String {
    format!("data:{media_type};base64,{data}")
}

pub(crate) fn normalize_image_part(
    media_type: &str,
    data: &str,
) -> Result<(String, String), LlmError> {
    let (canonical, clean) = crate::media::normalize_base64_media(media_type, data, None)
        .map_err(|message| LlmError::InvalidRequest { message })?;
    if !canonical.starts_with("image/") {
        return Err(LlmError::InvalidRequest {
            message: format!("unsupported image media type `{canonical}`"),
        });
    }
    Ok((canonical, clean))
}

pub(crate) fn normalize_document_part(
    media_type: &str,
    data: &str,
    filename: Option<&str>,
) -> Result<(String, String), LlmError> {
    crate::media::normalize_base64_media(media_type, data, filename)
        .map_err(|message| LlmError::InvalidRequest { message })
}

pub(crate) fn text_of(content: &[ContentPart]) -> String {
    content
        .iter()
        .filter_map(ContentPart::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Deep-merge a JSON overlay over a base object.
pub(crate) fn merge_json(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(key) {
                    Some(existing) => merge_json(existing, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (base, overlay) => *base = overlay.clone(),
    }
}

pub(crate) fn apply_body_overlays(body: &mut Value, model: &ResolvedModel) {
    let overlay = model.body();
    if !overlay.is_empty() {
        merge_json(body, &Value::Object(overlay));
    }
}

pub(crate) fn u64_at(value: &Value, path: &[&str]) -> Option<u64> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_u64()
}

pub(crate) fn parse_finite_cost(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

pub(crate) fn parse_cost_details(usage: &Value) -> Option<Map<String, Value>> {
    usage
        .get("cost_details")
        .and_then(Value::as_object)
        .filter(|obj| !obj.is_empty())
        .cloned()
}

pub(crate) fn json_error(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    let kind = error
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(message) = error.get("message").and_then(Value::as_str) {
        if let Some(kind) = kind
            && !message.starts_with(kind)
        {
            return Some(format!("{kind}: {message}"));
        }
        return Some(message.to_string());
    }
    if let Some(message) = error.as_str() {
        return Some(message.to_string());
    }
    if let Some(kind) = kind {
        return Some(kind.to_string());
    }
    Some(error.to_string())
}

/// Normalize a raw provider finish reason.
pub(crate) fn normalize_finish(raw: Option<&str>, has_tool_calls: bool) -> String {
    match raw {
        Some("stop" | "end" | "end_turn" | "stop_sequence" | "pause_turn" | "STOP") | None => {
            if has_tool_calls {
                "tool-calls".to_string()
            } else {
                "stop".to_string()
            }
        }
        Some("length" | "max_tokens" | "model_context_window_exceeded" | "MAX_TOKENS") => {
            "length".to_string()
        }
        Some(
            "content_filter" | "refusal" | "SAFETY" | "RECITATION" | "BLOCKLIST"
            | "PROHIBITED_CONTENT" | "SPII",
        ) => "content-filter".to_string(),
        Some("function_call" | "tool_calls" | "tool_use") => "tool-calls".to_string(),
        Some("error" | "MALFORMED_RESPONSE" | "MALFORMED_FUNCTION_CALL") => "error".to_string(),
        Some(_) => "unknown".to_string(),
    }
}

pub(crate) fn finish_event(reason: String, usage: Usage) -> LlmEvent {
    LlmEvent::Finish { reason, usage }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tool_input_repairs_unquoted_expectation() {
        let mut events = Vec::new();
        let raw = r#"{"command": "git rev-parse HEAD", "expectation": why=Read git HEAD/origin/status; expect matching SHAs and clean tree, "expect_seconds": 15, "intervene_after_seconds": 30}"#;
        let value = parse_tool_input(raw, &mut events);
        assert!(events.is_empty());
        assert_eq!(value["command"], "git rev-parse HEAD");
        assert_eq!(
            value["expectation"],
            "why=Read git HEAD/origin/status; expect matching SHAs and clean tree"
        );
        assert_eq!(value["expect_seconds"], 15);
    }

    #[test]
    fn parse_tool_input_preserves_malformed_json_without_provider_error() {
        let mut events = Vec::new();
        let raw = r#"{"command": "git status""#;
        let value = parse_tool_input(raw, &mut events);
        assert!(
            events.is_empty(),
            "malformed tool input must not emit ProviderError"
        );
        assert_eq!(value, Value::String(raw.to_string()));
    }

    #[test]
    fn anthropic_closed_tool_block_sets_tool_calls_finish_reason() {
        let mut decoder = anthropic::Decoder::default();
        let events_in = [
            SseEvent {
                event: Some("content_block_start".to_string()),
                data: r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read","input":{}}}"#.to_string(),
            },
            SseEvent {
                event: Some("content_block_delta".to_string()),
                data: r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.txt\"}"}}"#.to_string(),
            },
            SseEvent {
                event: Some("content_block_stop".to_string()),
                data: r#"{"type":"content_block_stop","index":0}"#.to_string(),
            },
            SseEvent {
                event: Some("message_delta".to_string()),
                data: r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#.to_string(),
            },
            SseEvent {
                event: Some("message_stop".to_string()),
                data: r#"{"type":"message_stop"}"#.to_string(),
            },
        ];
        let mut emitted = Vec::new();
        for ev in &events_in {
            emitted.extend(decoder.event(ev));
        }
        assert!(decoder.had_completion());
        let finish = emitted
            .iter()
            .find_map(|event| match event {
                LlmEvent::Finish { reason, .. } => Some(reason.as_str()),
                _ => None,
            })
            .expect("finish event");
        assert_eq!(finish, "tool-calls");
    }

    #[test]
    fn openai_closes_completed_tool_call_when_next_index_starts() {
        let mut decoder = openai::Decoder::default();
        let ev0 = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_0","function":{"name":"subagent","arguments":"{\"description\":\"first\","}}]}}]}"#.to_string(),
        });
        assert!(
            ev0.iter()
                .any(|ev| matches!(ev, LlmEvent::ToolInputStart { id, .. } if id == "call_0"))
        );
        assert!(!ev0.iter().any(|ev| matches!(ev, LlmEvent::ToolCall { .. })));

        let ev1 = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"prompt\":\"go\"}"}}]}}]}"#.to_string(),
        });
        assert!(!ev1.iter().any(|ev| matches!(ev, LlmEvent::ToolCall { .. })));

        let ev2 = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_1","function":{"name":"subagent","arguments":"{"}}]}}]}"#.to_string(),
        });
        assert!(ev2
            .iter()
            .any(|ev| matches!(ev, LlmEvent::ToolCall { id, name, .. } if id == "call_0" && name == "subagent")));
        assert!(
            ev2.iter()
                .any(|ev| matches!(ev, LlmEvent::ToolInputStart { id, .. } if id == "call_1"))
        );
    }

    #[test]
    fn openai_closes_tool_calls_on_finish_reason_before_done() {
        let mut decoder = openai::Decoder::default();
        let _ = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"subagent","arguments":"{\"description\":\"d\",\"prompt\":\"p\"}"}}]}}]}"#.to_string(),
        });
        let on_reason = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#.to_string(),
        });
        assert!(
            on_reason
                .iter()
                .any(|ev| matches!(ev, LlmEvent::ToolCall { id, .. } if id == "call_a"))
        );
        let on_done = decoder.event(&SseEvent {
            event: None,
            data: "[DONE]".to_string(),
        });
        assert!(
            on_done
                .iter()
                .any(|ev| matches!(ev, LlmEvent::Finish { reason, .. } if reason == "tool-calls"))
        );
    }

    #[test]
    fn json_error_preserves_error_type_for_classification() {
        let value = serde_json::json!({
            "error": {
                "type": "invalid_request_error",
                "message": "Could not read request body"
            }
        });
        let msg = json_error(&value).expect("error message");
        assert_eq!(msg, "invalid_request_error: Could not read request body");
        assert_eq!(
            crate::error::classify_provider_message(&msg),
            crate::error::FailureKind::InvalidRequest
        );
        assert!(!crate::error::classify_provider_message(&msg).is_retryable());
    }
}
