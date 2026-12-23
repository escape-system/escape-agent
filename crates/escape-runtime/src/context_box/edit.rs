use escape_store::{BOX_SCOPES, EditBox, StoreError};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::parse::{
    load_session_info, optional_bool, optional_enum, optional_i64, required_str, store_error,
};
use super::render::box_summary;

pub(super) struct BoxEditTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for BoxEditTool {
    fn name(&self) -> &'static str {
        "box_edit"
    }

    fn description(&self) -> &'static str {
        "Apply a targeted find-and-replace edit inside a live context box without rewriting the entire content. Fails if `find` is missing or ambiguous (unless `replace_all=true`) or on `expected_revision` mismatch."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Box key to edit."
                },
                "find": {
                    "type": "string",
                    "description": "Exact existing text to replace (must be non-empty)."
                },
                "replace": {
                    "type": "string",
                    "description": "Replacement text."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace every occurrence instead of requiring a unique match (default false)."
                },
                "scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Optional explicit scope (`tree`, `session`, or `project`); omits checks caller `session`, then `tree`, then `project`."
                },
                "expected_revision": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optimistic lock against current box revision (0 or omitted disables lock)."
                }
            },
            "required": ["key", "find", "replace"]
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let key = required_str(&input, "key")?;
        let find = input
            .get("find")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ToolError::new("`find` is required and must be non-empty"))?;
        let replace = input
            .get("replace")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new("`replace` must be a string"))?;
        let replace_all = optional_bool(&input, "replace_all")?.unwrap_or(false);
        let scope = optional_enum(
            &input,
            "scope",
            &BOX_SCOPES,
            "`scope` must be `tree`, `session`, or `project`",
        )?;
        let expected_revision = optional_i64(&input, "expected_revision")?.filter(|rev| *rev > 0);
        let session = load_session_info(&self.runtime, &ctx.session_id).await?;
        let root = self.runtime.box_root(&ctx.session_id).await?;
        let updated = self
            .runtime
            .inner
            .config
            .store
            .edit_box(EditBox {
                project_id: Some(session.project_id.to_string()),
                root_id: root,
                owner_session: ctx.session_id.clone(),
                scope,
                key: key.clone(),
                find: find.to_owned(),
                replace: replace.to_owned(),
                replace_all,
                expected_revision,
            })
            .await
            .map_err(|error| match error {
                StoreError::Invalid(message) | StoreError::NotFound(message) => {
                    ToolError::new(message)
                }
                other => store_error(&other),
            })?;
        let size = updated.get("size").and_then(Value::as_u64).unwrap_or(0);
        let revision = updated.get("revision").and_then(Value::as_i64).unwrap_or(1);
        let box_scope = updated
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("tree");
        Ok(ToolResult::text(format!(
            "Box `{key}` [{box_scope}] edited: {size} chars, revision {revision}."
        ))
        .with_metadata(json!({ "box": box_summary(&updated) })))
    }
}
