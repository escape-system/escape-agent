//! OpenAI-compatible `/chat/completions` protocol.

mod decode;

pub(crate) use decode::Decoder;

use serde_json::{Map, Value, json};

use super::{WireRequest, apply_body_overlays, data_url, text_of};
use crate::event::{ContentPart, LlmMessage, LlmRequest, Role};

pub(crate) fn request(request: &LlmRequest) -> WireRequest {
    let model = &request.model;
    let settings = model.settings();
    let mut messages = Vec::new();
    for system in &request.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &request.messages {
        lower_message(model, message, &mut messages);
    }

    let mut object = Map::new();
    object.insert("model".to_string(), json!(model.model_id()));
    object.insert("stream".to_string(), json!(true));
    object.insert("stream_options".to_string(), json!({"include_usage": true}));
    object.insert("messages".to_string(), Value::Array(messages));
    if !request.tools.is_empty() {
        object.insert(
            "tools".to_string(),
            Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": tool.name,
                                "description": tool.description,
                                "parameters": tool.input_schema,
                            }
                        })
                    })
                    .collect(),
            ),
        );
        if let Some(choice) = &request.options.tool_choice {
            object.insert("tool_choice".to_string(), tool_choice(choice));
        }
    }
    if let Some(temperature) = request.options.temperature {
        object.insert("temperature".to_string(), json!(temperature));
    }
    if let Some(top_p) = request.options.top_p {
        object.insert("top_p".to_string(), json!(top_p));
    }
    if let Some(max_tokens) = request.options.max_output_tokens {
        let field = model
            .model
            .compatibility
            .as_ref()
            .and_then(|compatibility| compatibility.max_tokens_field.as_deref())
            .unwrap_or("max_tokens");
        object.insert(field.to_string(), json!(max_tokens));
    }
    if let Some(effort) = settings.get("reasoningEffort").and_then(Value::as_str) {
        let clamped = request.options.thinking_cap.as_deref().map_or_else(
            || effort.to_owned(),
            |cap| super::clamp_thinking_level_str(effort, cap),
        );
        object.insert("reasoning_effort".to_string(), json!(clamped));
    }
    if let Some(thinking) = settings.get("thinking") {
        object.insert("thinking".to_string(), thinking.clone());
    }
    if let Some(reasoning) = settings.get("reasoning") {
        object.insert("reasoning".to_string(), reasoning.clone());
    }
    if let Some(enable) = settings.get("enableThinking") {
        object.insert("enable_thinking".to_string(), enable.clone());
    }
    if let Some(budget) = settings.get("thinkingBudget") {
        object.insert("thinking_budget".to_string(), budget.clone());
    }
    if let Some(cache_key) = &request.options.cache_key
        && !cache_key.is_empty()
        && (model.provider.id == "openai"
            || settings
                .get("promptCacheKey")
                .and_then(Value::as_bool)
                .unwrap_or(false))
    {
        object.insert("prompt_cache_key".to_string(), json!(cache_key));
    }
    let mut body = Value::Object(object);
    apply_body_overlays(&mut body, model);
    WireRequest {
        path: "/chat/completions".to_string(),
        body,
    }
}

fn tool_choice(choice: &str) -> Value {
    match choice {
        "auto" | "none" | "required" => json!(choice),
        name => json!({"type": "function", "function": {"name": name}}),
    }
}

fn lower_message(model: &crate::ResolvedModel, message: &LlmMessage, output: &mut Vec<Value>) {
    match message.role {
        Role::System => output.push(json!({
            "role": "system",
            "content": text_of(&message.content),
        })),
        Role::User => {
            let mut parts = Vec::new();
            let mut only_text = true;
            for part in &message.content {
                match part {
                    ContentPart::Text { text } => parts.push(json!({"type": "text", "text": text})),
                    ContentPart::Image { media_type, data } => {
                        only_text = false;
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": {"url": data_url(media_type, data)},
                        }));
                    }
                    ContentPart::Document {
                        media_type,
                        data,
                        filename,
                    } => {
                        only_text = false;
                        parts.push(json!({
                            "type": "file",
                            "file": {
                                "filename": filename.clone().unwrap_or_else(|| "document.pdf".to_string()),
                                "file_data": data_url(media_type, data),
                            }
                        }));
                    }
                    ContentPart::ToolCall { .. } | ContentPart::ToolResult { .. } => {}
                }
            }
            let content = if only_text {
                Value::String(text_of(&message.content))
            } else {
                Value::Array(parts)
            };
            output.push(json!({"role": "user", "content": content}));
        }
        Role::Assistant => {
            let text = text_of(&message.content);
            let calls: Vec<Value> = message
                .content
                .iter()
                .filter_map(|part| match part {
                    ContentPart::ToolCall { id, name, input } => Some(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": input.to_string(),
                        }
                    })),
                    _ => None,
                })
                .collect();
            let mut object = Map::new();
            object.insert("role".to_string(), json!("assistant"));
            object.insert(
                "content".to_string(),
                if text.is_empty() {
                    Value::Null
                } else {
                    Value::String(text)
                },
            );
            if !calls.is_empty() {
                object.insert("tool_calls".to_string(), Value::Array(calls));
            }
            // Replay the assistant's own reasoning only when the resolved route
            // accepts a scalar reasoning field (`compatibility.reasoningField`
            // or a DeepSeek route). `transcript.rs` attaches reasoning
            // unconditionally because `messages_from_store` is model-agnostic,
            // so endpoints without a declared scalar field (and structured
            // `reasoning_details` routes) must not receive a bare string.
            if let Some(reasoning) = &message.reasoning
                && !reasoning.is_empty()
                && let Some(field) = model_reasoning_field(model)
            {
                object.insert(field.to_string(), json!(reasoning));
            }
            output.push(Value::Object(object));
        }
        Role::Tool => {
            for part in &message.content {
                if let ContentPart::ToolResult {
                    tool_call_id,
                    content,
                    ..
                } = part
                {
                    output.push(json!({
                        "role": "tool",
                        "tool_call_id": tool_call_id,
                        "content": content,
                    }));
                }
            }
        }
    }
}

/// The scalar reasoning field this model's provider accepts back on assistant
/// messages (`compatibility.reasoningField`, e.g. `reasoning_content`).
///
/// Structured `reasoning_details` expects an object array rather than plain
/// text, and reserved `OpenAI` message keys are never overwritten.
fn model_reasoning_field(model: &crate::ResolvedModel) -> Option<&str> {
    let field = model
        .model
        .compatibility
        .as_ref()
        .and_then(|compatibility| compatibility.reasoning_field.as_deref())
        .or_else(|| {
            model
                .provider
                .compatibility
                .as_ref()
                .and_then(|compatibility| compatibility.reasoning_field.as_deref())
        })
        .or_else(|| is_deepseek_route(model).then_some("reasoning_content"))?;
    let trimmed = field.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed,
            "reasoning_details" | "role" | "content" | "refusal" | "tool_calls" | "tool_call_id"
        )
    {
        return None;
    }
    Some(trimmed)
}

fn is_deepseek_route(model: &crate::ResolvedModel) -> bool {
    let package = model
        .model
        .package
        .as_deref()
        .unwrap_or(&model.provider.package);
    model.provider.id == "deepseek"
        || package == "@opencode/ai/providers/deepseek"
        || model.base_url.to_ascii_lowercase().contains("deepseek.com")
}
