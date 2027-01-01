//! OpenAI-compatible `/chat/completions` protocol.

mod decode;

pub(crate) use decode::Decoder;

use serde_json::{Map, Value, json};

use super::{
    WireRequest, apply_body_overlays, data_url, normalize_document_part, normalize_image_part,
    text_of,
};
use crate::error::LlmError;
use crate::event::{ContentPart, LlmMessage, LlmRequest, Role};

pub(crate) fn request(request: &LlmRequest) -> Result<WireRequest, LlmError> {
    let model = &request.model;
    let settings = model.settings();
    let mut messages = Vec::new();
    for system in &request.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &request.messages {
        lower_message(model, message, &mut messages)?;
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
        let choice = request.options.tool_choice.as_deref().unwrap_or("auto");
        object.insert("tool_choice".to_string(), tool_choice(choice));
    }
    if model.model.capabilities.temperature != Some(false)
        && let Some(temperature) = request.options.temperature
    {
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
    Ok(WireRequest {
        path: "/chat/completions".to_string(),
        body,
    })
}

fn tool_choice(choice: &str) -> Value {
    match choice {
        "auto" | "none" | "required" => json!(choice),
        name => json!({"type": "function", "function": {"name": name}}),
    }
}

fn lower_user_content(content: &[ContentPart]) -> Result<Value, LlmError> {
    let mut parts = Vec::new();
    let mut only_text = true;
    for part in content {
        match part {
            ContentPart::Text { text } => parts.push(json!({"type": "text", "text": text})),
            ContentPart::Image { media_type, data } => {
                only_text = false;
                let (canonical_mime, clean_data) = normalize_image_part(media_type, data)?;
                parts.push(json!({
                    "type": "image_url",
                    "image_url": {"url": data_url(&canonical_mime, &clean_data)},
                }));
            }
            ContentPart::Document {
                media_type,
                data,
                filename,
            } => {
                only_text = false;
                let (canonical_mime, clean_data) =
                    normalize_document_part(media_type, data, filename.as_deref())?;
                let default_name = if canonical_mime == "application/pdf" {
                    "document.pdf"
                } else {
                    "file"
                };
                parts.push(json!({
                    "type": "file",
                    "file": {
                        "filename": filename.clone().unwrap_or_else(|| default_name.to_string()),
                        "file_data": data_url(&canonical_mime, &clean_data),
                    }
                }));
            }
            ContentPart::ToolCall { .. } | ContentPart::ToolResult { .. } => {}
        }
    }
    Ok(if only_text {
        Value::String(text_of(content))
    } else {
        Value::Array(parts)
    })
}

fn lower_message(
    model: &crate::ResolvedModel,
    message: &LlmMessage,
    output: &mut Vec<Value>,
) -> Result<(), LlmError> {
    match message.role {
        Role::System => output.push(json!({
            "role": "system",
            "content": text_of(&message.content),
        })),
        Role::User => {
            let content = lower_user_content(&message.content)?;
            output.push(json!({"role": "user", "content": content}));
        }
        Role::Assistant => {
            let text = text_of(&message.content);
            let calls: Vec<Value> = message
                .content
                .iter()
                .filter_map(|part| match part {
                    ContentPart::ToolCall { id, name, input } => {
                        let arguments = match input {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        Some(json!({
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": arguments,
                            }
                        }))
                    }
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
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::request;
    use crate::Catalog;
    use crate::error::LlmError;
    use crate::event::{ContentPart, LlmMessage, LlmOptions, LlmRequest, Role};
    use crate::registry::{CatalogPipeline, ProviderRegistry};
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::Value;

    fn malibu_model() -> crate::ResolvedModel {
        let reg = ProviderRegistry::builtin();
        let catalog = CatalogPipeline::new(&reg)
            .with_base(Catalog::default())
            .with_builtins(false)
            .build()
            .expect("catalog");
        catalog
            .resolve("malibu/deepseek-v4.1-flash-1214#high")
            .expect("malibu model resolves")
    }

    #[test]
    fn malibu_reasoning_effort_and_reasoning_content_round_trip() {
        let wire = request(&LlmRequest {
            model: malibu_model(),
            system: Vec::new(),
            messages: vec![LlmMessage {
                role: Role::Assistant,
                content: vec![ContentPart::Text {
                    text: "done".to_owned(),
                }],
                reasoning: Some("chain of thought".to_owned()),
            }],
            tools: Vec::new(),
            options: LlmOptions::default(),
        })
        .expect("wire request");
        assert_eq!(wire.path, "/chat/completions");
        assert_eq!(
            wire.body["stream_options"],
            serde_json::json!({"include_usage": true})
        );
        assert_eq!(wire.body["reasoning_effort"], "high");
        assert_eq!(
            wire.body["messages"][0]["reasoning_content"],
            "chain of thought"
        );
    }

    #[test]
    fn tool_call_string_input_is_not_double_encoded() {
        let raw_args = r#"{"command":"ls"}"#;
        let wire = request(&LlmRequest {
            model: malibu_model(),
            system: Vec::new(),
            messages: vec![LlmMessage::new(
                Role::Assistant,
                vec![ContentPart::tool_call(
                    "call_1",
                    "shell",
                    Value::String(raw_args.to_owned()),
                )],
            )],
            tools: Vec::new(),
            options: LlmOptions::default(),
        })
        .expect("wire request");
        assert_eq!(
            wire.body["messages"][0]["tool_calls"][0]["function"]["arguments"],
            raw_args
        );
    }

    #[test]
    fn rejects_empty_or_invalid_image_data_and_normalizes_valid_media() {
        let empty_err = request(&LlmRequest {
            model: malibu_model(),
            system: Vec::new(),
            messages: vec![LlmMessage::new(
                Role::User,
                vec![ContentPart::image("image/png", "   ")],
            )],
            tools: Vec::new(),
            options: LlmOptions::default(),
        })
        .unwrap_err();
        assert!(matches!(empty_err, LlmError::InvalidRequest { .. }));

        let png_b64 = STANDARD.encode(b"\x89PNG\r\n\x1a\nbody");
        let wrapped = format!("data:image/jpeg;base64,data:image/png;base64, {png_b64}\n");
        let wire = request(&LlmRequest {
            model: malibu_model(),
            system: Vec::new(),
            messages: vec![LlmMessage::new(
                Role::User,
                vec![ContentPart::image("image/jpeg", wrapped)],
            )],
            tools: Vec::new(),
            options: LlmOptions::default(),
        })
        .expect("normalized image");
        assert_eq!(
            wire.body["messages"][0]["content"][0]["image_url"]["url"],
            format!("data:image/png;base64,{png_b64}")
        );
    }

    #[test]
    fn suppresses_temperature_only_when_explicitly_false_and_defaults_tool_choice_auto() {
        let mut model = malibu_model();
        let tools = vec![crate::event::ToolDef::new(
            "read",
            "Read a file",
            serde_json::json!({"type": "object"}),
        )];

        // Some(true): temperature emitted; unset tool_choice defaults to "auto".
        std::sync::Arc::make_mut(&mut model.model.capabilities).temperature = Some(true);
        let wire_true = request(&LlmRequest {
            model: model.clone(),
            system: Vec::new(),
            messages: vec![LlmMessage::user("hi")],
            tools: tools.clone(),
            options: LlmOptions {
                temperature: Some(1.0),
                ..LlmOptions::default()
            },
        })
        .expect("wire true");
        assert_eq!(wire_true.body["temperature"], serde_json::json!(1.0));
        assert_eq!(wire_true.body["tool_choice"], serde_json::json!("auto"));

        // None: temperature still emitted; explicit tool_choice preserved.
        std::sync::Arc::make_mut(&mut model.model.capabilities).temperature = None;
        let wire_none = request(&LlmRequest {
            model: model.clone(),
            system: Vec::new(),
            messages: vec![LlmMessage::user("hi")],
            tools: tools.clone(),
            options: LlmOptions {
                temperature: Some(0.4),
                tool_choice: Some("required".to_owned()),
                ..LlmOptions::default()
            },
        })
        .expect("wire none");
        assert_eq!(wire_none.body["temperature"], serde_json::json!(0.4));
        assert_eq!(wire_none.body["tool_choice"], serde_json::json!("required"));

        // Some(false): temperature omitted cleanly.
        std::sync::Arc::make_mut(&mut model.model.capabilities).temperature = Some(false);
        let wire_false = request(&LlmRequest {
            model,
            system: Vec::new(),
            messages: vec![LlmMessage::user("hi")],
            tools,
            options: LlmOptions {
                temperature: Some(0.4),
                ..LlmOptions::default()
            },
        })
        .expect("wire false");
        assert!(wire_false.body.get("temperature").is_none());
        assert_eq!(wire_false.body["tool_choice"], serde_json::json!("auto"));
    }
}
