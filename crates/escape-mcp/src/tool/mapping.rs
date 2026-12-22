use std::borrow::Cow;

use serde_json::{Map, Value, json};

use crate::error::{McpError, McpResult};

use super::unicode_tags::{has_unicode_tags, strip_unicode_tags};
use super::{MAX_RESULT_MEDIA_BYTES, MAX_RESULT_TEXT_BYTES};

const WHY_MAX_CHARS: usize = 160;

fn expectation_schema() -> Value {
    json!({
        "type": "object",
        "description": "What this call expects and when the observer may intervene.",
        "properties": {
            "why": {
                "type": "string",
                "maxLength": WHY_MAX_CHARS,
                "description": "One sentence: action and expected outcome."
            },
            "expect_seconds": {
                "type": "integer",
                "minimum": 1,
                "maximum": 3600
            },
            "intervene_after_seconds": {
                "type": "integer",
                "minimum": 3,
                "maximum": 3600
            }
        },
        "required": ["why", "expect_seconds", "intervene_after_seconds"],
        "additionalProperties": false
    })
}

/// Patches a JSON Schema with the required `expectation` property.
#[must_use]
pub fn patch_expectation(schema: &Value) -> Value {
    let mut patched = schema.clone();
    let Some(object) = patched.as_object_mut() else {
        return json!({
            "type": "object",
            "properties": {"expectation": expectation_schema()},
            "required": ["expectation"]
        });
    };
    object
        .entry("type")
        .or_insert_with(|| Value::String("object".to_owned()));
    let properties = object
        .entry("properties")
        .or_insert_with(|| Value::Object(Map::new()));
    if !properties.is_object() {
        *properties = Value::Object(Map::new());
    }
    if let Some(properties) = properties.as_object_mut() {
        properties.insert("expectation".to_owned(), expectation_schema());
    }
    let required = object
        .entry("required")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !required.is_array() {
        *required = Value::Array(Vec::new());
    }
    if let Some(required) = required.as_array_mut()
        && !required.iter().any(|item| item == "expectation")
    {
        required.push(Value::String("expectation".to_owned()));
    }
    patched
}

/// Removes `expectation` from tool arguments.
pub fn strip_expectation(arguments: &mut Map<String, Value>) -> Option<Value> {
    arguments.remove("expectation")
}

/// One mapped content part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpContent {
    /// Text content.
    Text { text: String },
    /// Base64 media content.
    Media {
        data: String,
        mime_type: String,
        uri: Option<String>,
    },
}

impl McpContent {
    /// Text of this part, when it is text.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text),
            Self::Media { .. } => None,
        }
    }
}

/// Mapped `tools/call` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolOutput {
    pub content: Vec<McpContent>,
    /// `structuredContent`, when the server sent it.
    pub structured: Option<Value>,
}

impl McpToolOutput {
    /// Concatenated text parts joined with a newline.
    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(McpContent::as_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `metadata.structured` for the runtime, when the server sent structured content.
    #[must_use]
    pub fn metadata(&self) -> Option<Value> {
        self.structured
            .as_ref()
            .map(|structured| serde_json::json!({"structured": structured}))
    }
}

/// Maps a raw `tools/call` result per docs/09.
///
/// `isError` becomes [`McpError::ToolReturnedError`] carrying the joined text.
#[allow(
    clippy::too_many_lines,
    reason = "one exhaustive mapping of the MCP content union reads better as a single match"
)]
pub fn map_call_result(
    server: &str,
    tool: &str,
    result: &Value,
    has_output_schema: bool,
) -> McpResult<McpToolOutput> {
    let Some(object) = result.as_object() else {
        return Err(McpError::Protocol(
            "tools/call result is not an object".to_owned(),
        ));
    };
    let is_error = object
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let structured = object
        .get("structuredContent")
        .filter(|value| !value.is_null())
        .cloned();
    let mut content = Vec::new();
    let mut text_budget = MAX_RESULT_TEXT_BYTES;

    let parts = match object.get("content") {
        Some(Value::Array(parts)) => parts.as_slice(),
        Some(Value::Null) | None => &[],
        Some(_) => {
            return Err(McpError::Protocol(
                "tools/call content is not an array".to_owned(),
            ));
        }
    };

    for part in parts {
        let Some(part) = part.as_object() else {
            tracing::warn!(%server, %tool, "skipping non-object MCP content part");
            continue;
        };
        let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "text" => {
                let Some(text) = part.get("text").and_then(Value::as_str) else {
                    return Err(McpError::Protocol(
                        "text content part has no text".to_owned(),
                    ));
                };
                push_text(&mut content, &mut text_budget, text);
            }
            "image" | "audio" => {
                let (Some(data), Some(mime)) = (
                    part.get("data").and_then(Value::as_str),
                    part.get("mimeType").and_then(Value::as_str),
                ) else {
                    return Err(McpError::Protocol(format!(
                        "{kind} content part is missing data or mimeType"
                    )));
                };
                push_media(
                    &mut content,
                    data,
                    mime,
                    part.get("uri").and_then(Value::as_str),
                );
            }
            "resource_link" => {
                let Some(uri) = part.get("uri").and_then(Value::as_str) else {
                    return Err(McpError::Protocol(
                        "resource_link content part has no uri".to_owned(),
                    ));
                };
                push_text(&mut content, &mut text_budget, uri);
            }
            "resource" => {
                let Some(resource) = part.get("resource").and_then(Value::as_object) else {
                    return Err(McpError::Protocol(
                        "resource content part has no resource object".to_owned(),
                    ));
                };
                let uri = resource
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(text) = resource.get("text").and_then(Value::as_str) {
                    push_text(&mut content, &mut text_budget, text);
                } else if let (Some(blob), Some(mime)) = (
                    resource.get("blob").and_then(Value::as_str),
                    resource.get("mimeType").and_then(Value::as_str),
                ) {
                    push_media(&mut content, blob, mime, Some(uri));
                } else {
                    push_text(&mut content, &mut text_budget, uri);
                }
            }
            other => {
                tracing::warn!(%server, %tool, kind = %other, "skipping unsupported MCP content part");
            }
        }
    }

    if is_error {
        let message = content
            .iter()
            .filter_map(McpContent::as_text)
            .collect::<Vec<_>>()
            .join("\n");
        let message = message.trim();
        return Err(McpError::ToolReturnedError {
            server: server.to_owned(),
            tool: tool.to_owned(),
            message: if message.is_empty() {
                "MCP tool returned an error".to_owned()
            } else {
                message.to_owned()
            },
        });
    }

    if let Some(structured) = &structured
        && !has_output_schema
        && !content.iter().any(|part| part.as_text().is_some())
    {
        let text = serde_json::to_string(structured).map_err(|error| {
            McpError::Protocol(format!("structuredContent is not JSON: {error}"))
        })?;
        push_text(&mut content, &mut text_budget, &text);
    }

    Ok(McpToolOutput {
        content,
        structured,
    })
}

fn push_text(content: &mut Vec<McpContent>, budget: &mut usize, text: &str) {
    if *budget == 0 {
        return;
    }
    let cleaned = if has_unicode_tags(text) {
        Cow::Owned(strip_unicode_tags(text))
    } else {
        Cow::Borrowed(text)
    };
    let (text, truncated) = truncate_utf8(&cleaned, *budget);
    *budget = budget.saturating_sub(text.len());
    let mut owned = text.to_owned();
    if truncated {
        owned.push_str("\n[output truncated at 1 MiB]");
    }
    content.push(McpContent::Text { text: owned });
}

fn push_media(content: &mut Vec<McpContent>, data: &str, mime: &str, uri: Option<&str>) {
    let decoded_bytes = data.len().saturating_mul(3) / 4;
    if decoded_bytes > MAX_RESULT_MEDIA_BYTES {
        content.push(McpContent::Text {
            text: format!(
                "[media omitted: {mime} part is {decoded_bytes} bytes, exceeding the 15 MiB limit]"
            ),
        });
        return;
    }
    content.push(McpContent::Media {
        data: data.to_owned(),
        mime_type: mime.to_owned(),
        uri: uri.map(str::to_owned),
    });
}

fn truncate_utf8(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}
