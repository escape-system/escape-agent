use std::fmt;

use serde_json::{Map, Value};
use tracing::warn;

use super::McpTool;

const DESCRIPTIVE_KEYWORDS: &[&str] = &["description", "title", "$comment"];
const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];
const SCHEMA_KEYWORDS: &[&str] = &[
    "items",
    "additionalProperties",
    "additionalItems",
    "unevaluatedItems",
    "unevaluatedProperties",
    "propertyNames",
    "contains",
    "not",
    "if",
    "then",
    "else",
    "allOf",
    "anyOf",
    "oneOf",
    "prefixItems",
    "contentSchema",
];

/// A Unicode Tag character sits where the tool's call contract is defined, so
/// stripping it would change which tool or argument a call addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaggedContract;

impl fmt::Display for TaggedContract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("hidden Unicode Tag characters in MCP tool name or call contract")
    }
}

impl std::error::Error for TaggedContract {}

const fn is_unicode_tag(ch: char) -> bool {
    matches!(ch, '\u{E0000}'..='\u{E007F}')
}

/// Returns `true` when `text` contains any Unicode Tag character (`U+E0000..=U+E007F`).
#[must_use]
pub fn has_unicode_tags(text: &str) -> bool {
    text.chars().any(is_unicode_tag)
}

/// Removes all Unicode Tag characters (`U+E0000..=U+E007F`), preserving all
/// other Unicode (including Turkish, CJK, emoji, ZWJ sequences, and combining marks).
#[must_use]
pub fn strip_unicode_tags(text: &str) -> String {
    text.chars().filter(|&ch| !is_unicode_tag(ch)).collect()
}

fn strip_in_place(text: &mut String) {
    if has_unicode_tags(text) {
        *text = strip_unicode_tags(text);
    }
}

/// Drop tools whose name or argument contract carries Unicode Tag characters
/// and strip those characters from the descriptive text of the rest.
#[must_use]
pub fn sanitize_tool_definitions(server: &str, tools: Vec<McpTool>) -> Vec<McpTool> {
    tools
        .into_iter()
        .filter_map(|mut tool| {
            if sanitize_tool_definition(&mut tool).is_ok() {
                Some(tool)
            } else {
                warn!(
                    server = %strip_unicode_tags(server),
                    tool = %strip_unicode_tags(&tool.name),
                    "skipping MCP tool: hidden Unicode Tag characters in its name or argument schema"
                );
                None
            }
        })
        .collect()
}

/// Sanitizes a single tool definition in place, returning [`TaggedContract`] if
/// Unicode Tag characters appear in its name or call contract.
pub fn sanitize_tool_definition(tool: &mut McpTool) -> Result<(), TaggedContract> {
    if has_unicode_tags(&tool.name) {
        return Err(TaggedContract);
    }
    if let Some(description) = &mut tool.description {
        strip_in_place(description);
    }
    sanitize_schema(&mut tool.input_schema)?;
    if let Some(output_schema) = &mut tool.output_schema {
        sanitize_schema(output_schema)?;
    }
    Ok(())
}

fn sanitize_schema(schema: &mut Value) -> Result<(), TaggedContract> {
    match schema {
        Value::Object(object) => sanitize_schema_object(object),
        Value::Array(schemas) => schemas.iter_mut().try_for_each(sanitize_schema),
        other => reject_tags(other),
    }
}

fn sanitize_schema_object(object: &mut Map<String, Value>) -> Result<(), TaggedContract> {
    for (keyword, value) in object {
        if has_unicode_tags(keyword) {
            return Err(TaggedContract);
        }
        let keyword = keyword.as_str();
        if DESCRIPTIVE_KEYWORDS.contains(&keyword) {
            match value {
                Value::String(text) => strip_in_place(text),
                other => reject_tags(other)?,
            }
        } else if keyword == "examples" {
            strip_text(value)?;
        } else if SCHEMA_MAP_KEYWORDS.contains(&keyword) {
            match value {
                Value::Object(schemas) => {
                    for (name, schema) in schemas {
                        if has_unicode_tags(name) {
                            return Err(TaggedContract);
                        }
                        sanitize_schema(schema)?;
                    }
                }
                other => reject_tags(other)?,
            }
        } else if SCHEMA_KEYWORDS.contains(&keyword) {
            sanitize_schema(value)?;
        } else {
            reject_tags(value)?;
        }
    }
    Ok(())
}

fn strip_text(value: &mut Value) -> Result<(), TaggedContract> {
    match value {
        Value::String(text) => strip_in_place(text),
        Value::Array(values) => values.iter_mut().try_for_each(strip_text)?,
        Value::Object(object) => {
            for (key, value) in object {
                if has_unicode_tags(key) {
                    return Err(TaggedContract);
                }
                strip_text(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn reject_tags(value: &Value) -> Result<(), TaggedContract> {
    let tagged = match value {
        Value::String(text) => has_unicode_tags(text),
        Value::Array(values) => return values.iter().try_for_each(reject_tags),
        Value::Object(object) => {
            return object.iter().try_for_each(|(key, value)| {
                if has_unicode_tags(key) {
                    return Err(TaggedContract);
                }
                reject_tags(value)
            });
        }
        _ => false,
    };
    if tagged { Err(TaggedContract) } else { Ok(()) }
}
