//! `OpenAI` `/responses` protocol.

mod decode;
mod events;

pub(crate) use decode::Decoder;

use serde_json::{Map, Value, json};

use super::{
    WireRequest, apply_body_overlays, clamp_thinking_level_str, data_url, normalize_document_part,
    normalize_image_part,
};
use crate::error::LlmError;
use crate::event::{ContentPart, LlmMessage, LlmRequest, Role};

pub(crate) fn request(request: &LlmRequest) -> Result<WireRequest, LlmError> {
    let model = &request.model;
    let settings = model.settings();

    let mut input = Vec::new();
    if !request.system.is_empty() {
        input.push(json!({
            "type": "message",
            "role": "developer",
            "content": request.system.join("\n\n"),
        }));
    }
    for message in &request.messages {
        push_message(&mut input, message)?;
    }

    let mut body = Map::new();
    body.insert("model".to_owned(), json!(model.model_id()));
    body.insert("input".to_owned(), Value::Array(input));
    body.insert("stream".to_owned(), json!(true));

    let store = request
        .options
        .store
        .or_else(|| settings.get("store").and_then(Value::as_bool))
        .unwrap_or(false);
    body.insert("store".to_owned(), json!(store));

    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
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
            .collect();
        body.insert("tools".to_owned(), Value::Array(tools));
        if let Some(choice) = &request.options.tool_choice {
            body.insert("tool_choice".to_owned(), tool_choice(choice));
        }
    }

    if let Some(max_tokens) = request.options.max_output_tokens {
        body.insert("max_output_tokens".to_owned(), json!(max_tokens));
    }
    if model.model.capabilities.temperature != Some(false)
        && let Some(temperature) = request.options.temperature
    {
        body.insert("temperature".to_owned(), json!(temperature));
    }
    if let Some(top_p) = request.options.top_p {
        body.insert("top_p".to_owned(), json!(top_p));
    }
    if let Some(cache_key) = &request.options.cache_key
        && !cache_key.is_empty()
        && (model.provider.id == "openai"
            || settings
                .get("promptCacheKey")
                .and_then(Value::as_bool)
                .unwrap_or(false))
    {
        body.insert("prompt_cache_key".to_owned(), json!(cache_key));
    }

    let mut reasoning = Map::new();
    if let Some(effort) = settings.get("reasoningEffort").and_then(Value::as_str) {
        let clamped = request.options.thinking_cap.as_deref().map_or_else(
            || effort.to_owned(),
            |cap| clamp_thinking_level_str(effort, cap),
        );
        reasoning.insert("effort".to_owned(), json!(clamped));
    }
    if let Some(summary) = settings.get("reasoningSummary").and_then(Value::as_str) {
        reasoning.insert("summary".to_owned(), json!(summary));
    }
    if !reasoning.is_empty() {
        body.insert("reasoning".to_owned(), Value::Object(reasoning));
    }

    if let Some(include) = settings.get("include").and_then(Value::as_array)
        && !include.is_empty()
    {
        body.insert("include".to_owned(), Value::Array(include.clone()));
    } else if body.contains_key("reasoning") {
        body.insert("include".to_owned(), json!(["reasoning.encrypted_content"]));
    }

    let mut value = Value::Object(body);
    apply_body_overlays(&mut value, model);

    Ok(WireRequest {
        path: "/responses".to_owned(),
        body: value,
    })
}

fn tool_choice(choice: &str) -> Value {
    match choice {
        "auto" | "none" | "required" => json!(choice),
        name => json!({"type": "function", "name": name}),
    }
}

fn push_message(input: &mut Vec<Value>, message: &LlmMessage) -> Result<(), LlmError> {
    match message.role {
        Role::System => {
            let text = message
                .content
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                input.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": text,
                }));
            }
        }
        Role::User => push_user_message(input, &message.content)?,
        Role::Assistant => push_assistant_message(input, &message.content),
        Role::Tool => push_tool_message(input, &message.content),
    }
    Ok(())
}

fn push_user_message(input: &mut Vec<Value>, content: &[ContentPart]) -> Result<(), LlmError> {
    let mut parts = Vec::new();
    for part in content {
        match part {
            ContentPart::Text { text } => {
                parts.push(json!({ "type": "input_text", "text": text }));
            }
            ContentPart::Image { data, media_type } => {
                let (canonical_mime, clean_data) = normalize_image_part(media_type, data)?;
                parts.push(json!({
                    "type": "input_image",
                    "image_url": data_url(&canonical_mime, &clean_data),
                }));
            }
            ContentPart::Document {
                data,
                media_type,
                filename,
            } => {
                let (canonical_mime, clean_data) =
                    normalize_document_part(media_type, data, filename.as_deref())?;
                let default_name = if canonical_mime == "application/pdf" {
                    "document.pdf"
                } else {
                    "file"
                };
                parts.push(json!({
                    "type": "input_file",
                    "filename": filename.as_deref().unwrap_or(default_name),
                    "file_data": data_url(&canonical_mime, &clean_data),
                }));
            }
            ContentPart::ToolCall { .. } | ContentPart::ToolResult { .. } => {}
        }
    }
    if !parts.is_empty() {
        input.push(json!({
            "type": "message",
            "role": "user",
            "content": parts,
        }));
    }
    Ok(())
}

fn push_assistant_message(input: &mut Vec<Value>, content: &[ContentPart]) {
    let mut text_parts = Vec::new();
    for part in content {
        match part {
            ContentPart::Text { text } if !text.is_empty() => {
                text_parts.push(json!({ "type": "output_text", "text": text }));
            }
            ContentPart::ToolCall {
                id,
                name,
                input: args_val,
            } => {
                if !text_parts.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "status": "completed",
                        "content": std::mem::take(&mut text_parts),
                    }));
                }
                let args = match args_val {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                input.push(json!({
                    "type": "function_call",
                    "call_id": id,
                    "name": name,
                    "arguments": args,
                }));
            }
            _ => {}
        }
    }
    if !text_parts.is_empty() {
        input.push(json!({
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": text_parts,
        }));
    }
}

fn push_tool_message(input: &mut Vec<Value>, content: &[ContentPart]) {
    for part in content {
        if let ContentPart::ToolResult {
            tool_call_id,
            content,
            ..
        } = part
        {
            input.push(json!({
                "type": "function_call_output",
                "call_id": tool_call_id,
                "output": content,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    #[test]
    fn responses_normalizes_image_and_rejects_empty_media() {
        let mut input = Vec::new();
        let err =
            push_user_message(&mut input, &[ContentPart::image("image/png", "")]).unwrap_err();
        assert!(matches!(err, LlmError::InvalidRequest { .. }));

        let png_b64 = STANDARD.encode(b"\x89PNG\r\n\x1a\nimg");
        push_user_message(
            &mut input,
            &[ContentPart::image(
                "image/jpeg",
                format!("data:image/jpeg;base64, {png_b64}"),
            )],
        )
        .expect("normalized");
        assert_eq!(
            input[0]["content"][0]["image_url"],
            format!("data:image/png;base64,{png_b64}")
        );
    }
}
