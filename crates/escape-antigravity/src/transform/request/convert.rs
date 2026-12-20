//! Style overrides, catalog variant options, and `escape_llm::LlmMessage` conversion helpers.

use crate::accounts::ModelFamily;
use crate::constants::HeaderStyle;
use crate::transform::model_resolver::{
    ResolvedTargetModel, ThinkingMode, is_dynamic_tiered_gemini4_base, is_known_tiered_gemini_base,
};
use escape_llm::{ContentPart, LlmMessage, Role};
use serde_json::{Map, Value, json};

pub(super) fn apply_style_override(resolved: &mut ResolvedTargetModel, style: HeaderStyle) {
    resolved.header_style = style;
    let model = resolved.actual_model.clone();
    if style == HeaderStyle::GeminiCli {
        if model.starts_with("gemini-3.1-pro") && !model.ends_with("-preview") {
            "gemini-3.1-pro-preview".clone_into(&mut resolved.actual_model);
        } else if model.starts_with("gemini-3-pro") && !model.ends_with("-preview") {
            "gemini-3-pro-preview".clone_into(&mut resolved.actual_model);
        } else if model == "gemini-3-flash" {
            "gemini-3-flash-preview".clone_into(&mut resolved.actual_model);
        } else if let Some(base) = strip_antigravity_tier_for_cli(&model) {
            base.clone_into(&mut resolved.actual_model);
        }
    } else if style == HeaderStyle::Antigravity {
        if model == "gemini-3-flash-preview" {
            "gemini-3-flash".clone_into(&mut resolved.actual_model);
        } else if model == "gemini-3.1-pro-preview" {
            "gemini-3.1-pro".clone_into(&mut resolved.actual_model);
        } else if model == "gemini-3-pro-preview" {
            "gemini-3-pro".clone_into(&mut resolved.actual_model);
        }
        sync_actual_model_tier(resolved, true);
    }
}

fn strip_antigravity_tier_for_cli(model: &str) -> Option<&str> {
    let (base, had_suffix) = split_known_tier_suffix(model);
    if had_suffix && (is_known_tiered_gemini_base(base) || is_dynamic_tiered_gemini4_base(base)) {
        return Some(base);
    }
    None
}

fn split_known_tier_suffix(model: &str) -> (&str, bool) {
    for suffix in [
        "-extra-low",
        "-minimal",
        "-low",
        "-medium",
        "-high",
        "-xhigh",
    ] {
        if let Some(base) = model.strip_suffix(suffix)
            && !base.is_empty()
        {
            return (base, true);
        }
    }
    (model, false)
}

fn sync_actual_model_tier(resolved: &mut ResolvedTargetModel, preserve_unsuffixed_dynamic: bool) {
    if resolved.header_style != HeaderStyle::Antigravity {
        return;
    }
    let (raw_base, had_suffix) = split_known_tier_suffix(&resolved.actual_model);
    let base = raw_base.to_owned();
    let lvl_tier = match &resolved.thinking {
        ThinkingMode::GeminiLevel(lvl) => Some(lvl.to_ascii_lowercase()),
        _ => None,
    };

    if matches!(
        base.as_str(),
        "gemini-4-hydrogen" | "gemini-4-neon" | "gemini-4-helium"
    ) {
        let tier = match lvl_tier.as_deref() {
            Some("extra-low" | "minimal" | "low") => "low",
            Some("medium") => "medium",
            Some("xhigh" | "extra" | "max") => "xhigh",
            _ => "high",
        };
        resolved.actual_model = format!("{base}-{tier}");
    } else if matches!(
        base.as_str(),
        "gemini-4-argon" | "gemini-4-carbon" | "gemini-3.8-flash"
    ) {
        let tier = match lvl_tier.as_deref() {
            Some("extra-low" | "minimal" | "low") => "low",
            Some("high" | "max" | "xhigh" | "extra") => "high",
            _ => "medium",
        };
        resolved.actual_model = format!("{base}-{tier}");
    } else if is_dynamic_tiered_gemini4_base(&base) {
        if let Some(lvl) = lvl_tier.as_deref()
            && (had_suffix || !preserve_unsuffixed_dynamic)
        {
            let tier = match lvl {
                "extra-low" | "minimal" | "low" => "low",
                "medium" => "medium",
                "xhigh" | "extra" | "max" => "xhigh",
                _ => "high",
            };
            resolved.actual_model = format!("{base}-{tier}");
        }
    } else if base == "gemini-3.1-pro" || base == "gemini-3-pro" {
        let tier = match lvl_tier.as_deref() {
            Some("extra-low" | "minimal" | "low") => "low",
            _ => "high",
        };
        resolved.actual_model = format!("{base}-{tier}");
    } else if base == "claude-opus-5-5" || base == "claude-sonnet-5-5" {
        let tier = match &resolved.thinking {
            ThinkingMode::Disabled => "low",
            ThinkingMode::Budget(b) if *b <= 8192 => "low",
            ThinkingMode::Budget(b) if *b <= 16384 => "medium",
            ThinkingMode::Budget(_) => "high",
            ThinkingMode::GeminiLevel(l) => match l.to_ascii_lowercase().as_str() {
                "extra-low" | "minimal" | "low" => "low",
                "high" | "max" | "xhigh" => "high",
                _ => "medium",
            },
        };
        resolved.actual_model = format!("{base}-{tier}");
    }
}

pub(super) fn apply_catalog_variant_options(
    resolved: &mut ResolvedTargetModel,
    options: &Map<String, Value>,
) {
    if options
        .get("thinking")
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        == Some("disabled")
        || options
            .get("thinkingConfig")
            .and_then(|v| v.get("includeThoughts"))
            .and_then(Value::as_bool)
            == Some(false)
    {
        resolved.thinking = ThinkingMode::Disabled;
        sync_actual_model_tier(resolved, false);
        return;
    }
    if let Some(lvl) = options
        .get("thinkingLevel")
        .or_else(|| options.get("reasoningEffort"))
        .or_else(|| options.get("effort"))
        .and_then(Value::as_str)
        .or_else(|| {
            options
                .get("thinkingConfig")
                .and_then(|v| v.get("thinkingLevel"))
                .and_then(Value::as_str)
        })
    {
        if lvl.eq_ignore_ascii_case("none") || lvl.eq_ignore_ascii_case("disabled") {
            resolved.thinking = ThinkingMode::Disabled;
            sync_actual_model_tier(resolved, false);
            return;
        }
        if resolved.family == ModelFamily::Claude {
            let budget = match lvl.to_ascii_lowercase().as_str() {
                "minimal" | "low" => 8192,
                "high" | "max" | "xhigh" => 32768,
                _ => 16384,
            };
            resolved.thinking = ThinkingMode::Budget(budget);
        } else {
            resolved.thinking = ThinkingMode::GeminiLevel(lvl.to_owned());
        }
        sync_actual_model_tier(resolved, false);
        return;
    }
    if let Some(budget) = options
        .get("thinkingBudget")
        .and_then(Value::as_u64)
        .or_else(|| {
            options
                .get("thinkingConfig")
                .and_then(|v| v.get("thinkingBudget"))
                .and_then(Value::as_u64)
        })
        .and_then(|v| u32::try_from(v).ok())
    {
        resolved.thinking = if budget == 0 {
            ThinkingMode::Disabled
        } else {
            ThinkingMode::Budget(budget)
        };
        sync_actual_model_tier(resolved, false);
    }
}

pub(super) fn messages_to_cloud_code_contents(messages: &[LlmMessage]) -> Vec<Value> {
    let mut contents = Vec::with_capacity(messages.len());

    for msg in messages {
        let role = match msg.role {
            Role::Assistant => "model",
            Role::User | Role::Tool | Role::System => "user",
        };
        let mut parts = Vec::new();
        if msg.role == Role::Assistant
            && let Some(reasoning) = msg
                .reasoning
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            parts.push(json!({ "thought": true, "text": reasoning }));
        }
        for part in &msg.content {
            if let Some(part_json) = content_part_to_cloud_code(part) {
                parts.push(part_json);
            }
        }

        if !parts.is_empty() {
            contents.push(json!({
                "role": role,
                "parts": parts
            }));
        }
    }

    contents
}

fn content_part_to_cloud_code(part: &ContentPart) -> Option<Value> {
    match part {
        ContentPart::Text { text } => (!text.is_empty()).then(|| json!({ "text": text })),
        ContentPart::ToolCall { id, name, input } => Some(json!({
            "functionCall": {
                "id": id,
                "name": name,
                "args": input
            }
        })),
        ContentPart::ToolResult {
            tool_call_id,
            name,
            content,
            is_error,
        } => {
            let payload = if *is_error {
                json!({ "error": content })
            } else {
                json!({ "result": content })
            };
            let mut fr = Map::new();
            fr.insert("id".to_owned(), json!(tool_call_id));
            fr.insert("name".to_owned(), json!(name.as_deref().unwrap_or("tool")));
            fr.insert("response".to_owned(), payload);
            Some(json!({ "functionResponse": Value::Object(fr) }))
        }
        ContentPart::Image { media_type, data } => Some(
            match escape_llm::normalize_base64_media(media_type, data, None) {
                Ok((safe_mime, clean_b64)) if safe_mime.starts_with("image/") => {
                    json!({
                        "inlineData": {
                            "mimeType": safe_mime,
                            "data": clean_b64
                        }
                    })
                }
                _ => {
                    json!({
                        "text": "[Omitted unsupported or unsafe non-raster image attachment]"
                    })
                }
            },
        ),
        ContentPart::Document {
            media_type,
            data,
            filename,
        } => Some(
            match escape_llm::normalize_base64_media(media_type, data, filename.as_deref()) {
                Ok((canonical_mime, clean_b64)) => {
                    json!({
                        "inlineData": {
                            "mimeType": canonical_mime,
                            "data": clean_b64
                        }
                    })
                }
                Err(_) => {
                    json!({
                        "text": "[Omitted unsupported or invalid document attachment]"
                    })
                }
            },
        ),
    }
}

pub(super) fn generate_simple_uuid() -> String {
    let mut b: [u8; 16] = escape_types::random::random_bytes();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{}-{}-{}-{}-{}",
        escape_types::hex::encode(&b[0..4]),
        escape_types::hex::encode(&b[4..6]),
        escape_types::hex::encode(&b[6..8]),
        escape_types::hex::encode(&b[8..10]),
        escape_types::hex::encode(&b[10..16]),
    )
}
