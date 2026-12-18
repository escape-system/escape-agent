//! Style overrides, catalog variant options, and `escape_llm::LlmMessage` conversion helpers.

use crate::accounts::ModelFamily;
use crate::constants::HeaderStyle;
use crate::transform::model_resolver::{ResolvedTargetModel, ThinkingMode};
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
        sync_actual_model_tier(resolved);
    }
}

fn strip_antigravity_tier_for_cli(model: &str) -> Option<&str> {
    for prefix in [
        "gemini-4-hydrogen",
        "gemini-4-neon",
        "gemini-4-argon",
        "gemini-4-carbon",
        "gemini-3.8-flash",
    ] {
        if let Some(rest) = model.strip_prefix(prefix)
            && matches!(rest, "-minimal" | "-low" | "-medium" | "-high" | "-xhigh")
        {
            return Some(prefix);
        }
    }
    None
}

fn strip_known_tier_suffix(model: &str) -> &str {
    for suffix in ["-minimal", "-low", "-medium", "-high", "-xhigh"] {
        if let Some(base) = model.strip_suffix(suffix) {
            return base;
        }
    }
    model
}

fn sync_actual_model_tier(resolved: &mut ResolvedTargetModel) {
    if resolved.header_style != HeaderStyle::Antigravity {
        return;
    }
    let base = strip_known_tier_suffix(&resolved.actual_model).to_owned();
    let lvl_tier = match &resolved.thinking {
        ThinkingMode::GeminiLevel(lvl) => Some(lvl.to_ascii_lowercase()),
        _ => None,
    };

    if base == "gemini-4-hydrogen" || base == "gemini-4-neon" {
        let tier = match lvl_tier.as_deref() {
            Some("minimal" | "low") => "low",
            Some("medium") => "medium",
            Some("xhigh" | "extra" | "max") => "xhigh",
            _ => "high",
        };
        resolved.actual_model = format!("{base}-{tier}");
    } else if base == "gemini-4-argon" || base == "gemini-4-carbon" || base == "gemini-3.8-flash" {
        let tier = match lvl_tier.as_deref() {
            Some("minimal" | "low") => "low",
            Some("high" | "max" | "xhigh" | "extra") => "high",
            _ => "medium",
        };
        resolved.actual_model = format!("{base}-{tier}");
    } else if base == "gemini-3.1-pro" || base == "gemini-3-pro" {
        let tier = match lvl_tier.as_deref() {
            Some("minimal" | "low") => "low",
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
                "minimal" | "low" => "low",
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
        sync_actual_model_tier(resolved);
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
            sync_actual_model_tier(resolved);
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
        sync_actual_model_tier(resolved);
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
        sync_actual_model_tier(resolved);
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
        ContentPart::Image { media_type, data } => {
            let (effective_mime, b64) = match parse_data_url(data) {
                Some((inline_mime, raw_b64)) => (
                    if media_type.is_empty() {
                        inline_mime
                    } else {
                        media_type.as_str()
                    },
                    raw_b64,
                ),
                None => (media_type.as_str(), data.as_str()),
            };
            Some(
                if let Some(safe_mime) = escape_llm::resolve_image_mime(effective_mime, b64, None) {
                    json!({
                        "inlineData": {
                            "mimeType": safe_mime,
                            "data": b64
                        }
                    })
                } else {
                    json!({
                        "text": "[Omitted unsupported or unsafe non-raster image attachment]"
                    })
                },
            )
        }
        ContentPart::Document {
            media_type, data, ..
        } => Some(if let Some((inline_mime, b64)) = parse_data_url(data) {
            json!({
                "inlineData": {
                    "mimeType": if media_type.is_empty() { inline_mime } else { media_type.as_str() },
                    "data": b64
                }
            })
        } else {
            json!({
                "inlineData": {
                    "mimeType": media_type,
                    "data": data
                }
            })
        }),
    }
}

fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    Some((mime, data))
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
