use escape_store::{BOX_SCOPES, StoreError, WriteBox};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::MAX_BOX_WRITE_CHARS;
use super::parse::{
    load_session_info, optional_bool, optional_enum, optional_i64, optional_str,
    optional_string_array, required_str, store_error,
};
use super::render::box_summary;

pub(super) struct BoxWriteTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for BoxWriteTool {
    fn name(&self) -> &'static str {
        "box_write"
    }

    fn description(&self) -> &'static str {
        "Create, overwrite, or append to a context box across `tree` (default, shared within this session tree), `session` (private scratchpad in this session), or `project` (durable cross-session project knowledge; requires a non-empty `description`, `kind=\"stable\"`, and no credentials). Omitting `kind` or `tags` on an update/append preserves existing values; in-session `temporary` boxes expire at the next compaction."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Box key: lowercase letters, digits, `.`, `_`, `-`; 1..64 chars."
                },
                "content": {
                    "type": "string",
                    "description": "Full content (or the appended text when append is true); at most 60000 characters per call."
                },
                "scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Visibility: `tree` (default, shared with parent/subagents), `session` (private to this session), or `project` (durable across all sessions in this project)."
                },
                "kind": {
                    "type": "string",
                    "enum": ["stable", "temporary"],
                    "description": "Lifetime; defaults to `stable` when creating, preserved on update/append when omitted. `project` boxes must be `stable`."
                },
                "title": {
                    "type": "string",
                    "description": "Short display title kept when omitted on update."
                },
                "description": {
                    "type": "string",
                    "description": "One-line description shown in the prompt index (required when creating `scope=\"project\"`)."
                },
                "tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Free-form tags (preserved on update/append when omitted)."
                },
                "append": {
                    "type": "boolean",
                    "description": "Append content to the existing box instead of replacing it."
                },
                "expected_revision": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optimistic lock: fail if the live box revision differs (0 or omitted disables lock)."
                }
            },
            "required": ["key", "content"]
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let key = required_str(&input, "key")?;
        let content = input
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new("`content` is required"))?;
        if content.trim().is_empty() {
            return Err(ToolError::new(
                "`content` must not be empty or whitespace-only; write real text, call box_meta for metadata, or box_delete to remove",
            ));
        }
        if content.chars().count() > MAX_BOX_WRITE_CHARS {
            return Err(ToolError::new(format!(
                "one box_write call accepts at most {MAX_BOX_WRITE_CHARS} characters"
            )));
        }
        let scope = optional_enum(
            &input,
            "scope",
            &BOX_SCOPES,
            "`scope` must be `tree`, `session`, or `project`",
        )?;
        let kind = optional_enum(
            &input,
            "kind",
            &escape_store::BOX_KINDS,
            "`kind` must be `stable` or `temporary`",
        )?;
        let append = optional_bool(&input, "append")?.unwrap_or(false);
        let tags = optional_string_array(&input, "tags")?;
        let expected_revision = optional_i64(&input, "expected_revision")?.filter(|rev| *rev > 0);
        let session = load_session_info(&self.runtime, &ctx.session_id).await?;
        let root = self.runtime.box_root(&ctx.session_id).await?;
        let written = self
            .runtime
            .inner
            .config
            .store
            .write_box_scoped(
                WriteBox {
                    project_id: Some(session.project_id.to_string()),
                    root_id: root,
                    owner_session: ctx.session_id.clone(),
                    scope,
                    key: key.clone(),
                    title: optional_str(&input, "title"),
                    description: optional_str(&input, "description"),
                    kind,
                    tags,
                    content: content.to_owned(),
                    expected_revision,
                },
                append,
            )
            .await
            .map_err(|error| match error {
                StoreError::Invalid(message) => ToolError::new(message),
                other => store_error(&other),
            })?;
        let size = written.get("size").and_then(Value::as_u64).unwrap_or(0);
        let revision = written.get("revision").and_then(Value::as_i64).unwrap_or(1);
        let kind = written
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("stable");
        let box_scope = written
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("tree");
        Ok(ToolResult::text(format!(
            "Box `{key}` written [{kind}, {box_scope}], {size} chars, revision {revision}. The prompt index updates on the next turn."
        ))
        .with_metadata(json!({ "box": box_summary(&written) })))
    }
}
