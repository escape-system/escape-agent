//! MCP tool registration, schema patching and result mapping.

mod mapping;
mod schema_normalize;
mod unicode_tags;

#[cfg(test)]
mod tests;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::{McpError, McpResult};

pub use mapping::{
    McpContent, McpToolOutput, map_call_result, patch_expectation, strip_expectation,
};
pub use schema_normalize::{collapse_const_unions, normalize_input_schema};
pub use unicode_tags::{
    TaggedContract, has_unicode_tags, sanitize_tool_definition, sanitize_tool_definitions,
    strip_unicode_tags,
};

/// Text from one MCP result is capped at 1 MiB.
pub const MAX_RESULT_TEXT_BYTES: usize = 1024 * 1024;
/// One media part is capped at 15 MiB.
pub const MAX_RESULT_MEDIA_BYTES: usize = 15 * 1024 * 1024;
/// Maximum model-facing tool name length enforced across OpenAI/Anthropic/Gemini.
pub const MAX_EFFECTIVE_NAME_LEN: usize = 64;

/// Sanitizes one name segment (`[^A-Za-z0-9_-]` → `_`).
#[must_use]
pub fn sanitize(segment: &str) -> String {
    segment
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// Registry namespace for a server: its sanitized name.
#[must_use]
pub fn namespace(server: &str) -> String {
    sanitize(server)
}

/// Model-facing tool name: `<server>_<tool>`, both sanitized and bounded to
/// [`MAX_EFFECTIVE_NAME_LEN`] (64 ASCII chars) with a deterministic short hash
/// suffix when longer so model providers never reject oversized MCP tool names.
#[must_use]
pub fn effective_name(server: &str, tool: &str) -> String {
    let joined = format!("{}_{}", sanitize(server), sanitize(tool));
    if joined.len() <= MAX_EFFECTIVE_NAME_LEN {
        return joined;
    }
    let digest = Sha256::digest(joined.as_bytes());
    let suffix = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let max_prefix = MAX_EFFECTIVE_NAME_LEN - 1 - suffix.len();
    let trimmed = joined[..max_prefix].trim_end_matches('_');
    if trimmed.is_empty() {
        format!("{}_{suffix}", &joined[..max_prefix])
    } else {
        format!("{trimmed}_{suffix}")
    }
}

/// A validated tool advertised by an MCP server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub server: String,
    /// Sanitized server identifier.
    pub namespace: String,
    /// Name as the MCP server knows it.
    pub name: String,
    /// Name the model sees.
    pub effective_name: String,
    pub description: Option<String>,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
}

impl McpTool {
    /// Validates one `tools/list` entry. Invalid entries are rejected so the
    /// caller can drop them with a warning while keeping the rest.
    pub fn from_wire(server: &str, value: &Value) -> McpResult<Self> {
        let Some(object) = value.as_object() else {
            return Err(McpError::Protocol("tool is not an object".to_owned()));
        };
        let Some(name) = object.get("name").and_then(Value::as_str) else {
            return Err(McpError::Protocol("tool has no name".to_owned()));
        };
        if name.trim().is_empty() {
            return Err(McpError::Protocol("tool name is empty".to_owned()));
        }
        let Some(input_schema) = object.get("inputSchema").filter(|value| value.is_object()) else {
            return Err(McpError::Protocol(format!(
                "tool \"{name}\" has no object inputSchema"
            )));
        };
        if let Some(description) = object.get("description")
            && !description.is_string()
            && !description.is_null()
        {
            return Err(McpError::Protocol(format!(
                "tool \"{name}\" has a non-string description"
            )));
        }
        let output_schema = match object.get("outputSchema") {
            Some(value) if value.is_object() => Some(value.clone()),
            Some(value) if !value.is_null() => {
                return Err(McpError::Protocol(format!(
                    "tool \"{name}\" has a non-object outputSchema"
                )));
            }
            _ => None,
        };
        Ok(Self {
            server: server.to_owned(),
            namespace: namespace(server),
            name: name.to_owned(),
            effective_name: effective_name(server, name),
            description: object
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            input_schema: input_schema.clone(),
            output_schema,
        })
    }

    /// The JSON Schema shown to the model: the server schema with the
    /// required `expectation` property patched in.
    #[must_use]
    pub fn schema(&self) -> Value {
        patch_expectation(&self.input_schema)
    }

    /// Effective name used for permissions.
    #[must_use]
    pub fn permission_action(&self) -> &str {
        &self.effective_name
    }

    /// Calls this tool through `client`, stripping `expectation` first.
    pub async fn execute(
        &self,
        client: &crate::client::McpClient,
        mut arguments: Map<String, Value>,
    ) -> McpResult<McpToolOutput> {
        let _ = arguments.remove("expectation");
        let result = client
            .call_tool(&self.name, Value::Object(arguments))
            .await?;
        map_call_result(
            &self.server,
            &self.name,
            &result,
            self.output_schema.is_some(),
        )
    }
}
