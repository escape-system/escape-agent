//! Style overrides, catalog variant options, and `oc_llm::LlmMessage` conversion helpers.

use crate::accounts::ModelFamily;
use crate::constants::HeaderStyle;
use crate::transform::model_resolver::{ResolvedTargetModel, ThinkingMode};
use oc_llm::{ContentPart, LlmMessage, Role};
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
        let tier = match &resolved.thinking {
            ThinkingMode::GeminiLevel(lvl) => Some(lvl.as_str()),
            _ => None,
        };
        if model == "gemini-4-hydrogen" {
            resolved.actual_model = format!("gemini-4-hydrogen-{}", tier.unwrap_or("high"));
        } else if model == "gemini-4-argon" {
            resolved.actual_model = format!("gemini-4-argon-{}", tier.unwrap_or("medium"));
        } else if model == "gemini-3.8-flash" {
            resolved.actual_model = format!("gemini-3.8-flash-{}", tier.unwrap_or("medium"));
        }
    }
}

fn strip_antigravity_tier_for_cli(model: &str) -> Option<&str> {
    for prefix in ["gemini-4-hydrogen", "gemini-4-argon", "gemini-3.8-flash"] {
        if let Some(rest) = model.strip_prefix(prefix)
            && matches!(rest, "-low" | "-medium" | "-high" | "-xhigh")
        {
            return Some(prefix);
        }
    }
    None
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
        for part in &msg.content {
            match part {
                ContentPart::Text { text } => {
                    if !text.is_empty() {
                        parts.push(json!({ "text": text }));
                    }
                }
                ContentPart::ToolCall { id, name, input } => {
                    parts.push(json!({
                        "functionCall": {
                            "id": id,
                            "name": name,
                            "args": input
                        }
                    }));
                }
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
                    if let Some(tool_name) = name {
                        fr.insert("name".to_owned(), json!(tool_name));
                    } else {
                        fr.insert("name".to_owned(), json!("tool"));
                    }
                    fr.insert("response".to_owned(), payload);
                    parts.push(json!({ "functionResponse": Value::Object(fr) }));
                }
                ContentPart::Image { media_type, data }
                | ContentPart::Document {
                    media_type, data, ..
                } => {
                    if let Some((inline_mime, b64)) = parse_data_url(data) {
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": if media_type.is_empty() { inline_mime } else { media_type.as_str() },
                                "data": b64
                            }
                        }));
                    } else {
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": media_type,
                                "data": data
                            }
                        }));
                    }
                }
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

fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    Some((mime, data))
}

pub(super) fn generate_simple_uuid() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&b[0..4]),
        hex::encode(&b[4..6]),
        hex::encode(&b[6..8]),
        hex::encode(&b[8..10]),
        hex::encode(&b[10..16]),
    )
}
