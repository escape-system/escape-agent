use escape_store::BOX_SCOPES;
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::parse::{load_session_info, optional_enum, required_str, store_error};

pub(super) struct BoxDeleteTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for BoxDeleteTool {
    fn name(&self) -> &'static str {
        "box_delete"
    }

    fn description(&self) -> &'static str {
        "Soft-delete a context box. Checks caller `session`, then `tree`, then `project` unless `scope` is specified. The key becomes reusable; the deleted row stays for audit and is hidden from box_list, box_read, and the prompt index."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Box key to delete."
                },
                "scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Optional explicit scope (`tree`, `session`, or `project`)."
                }
            },
            "required": ["key"]
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let key = required_str(&input, "key")?;
        let scope = optional_enum(
            &input,
            "scope",
            &BOX_SCOPES,
            "`scope` must be `tree`, `session`, or `project`",
        )?;
        let session = load_session_info(&self.runtime, &ctx.session_id).await?;
        let root = self.runtime.box_root(&ctx.session_id).await?;
        let deleted = self
            .runtime
            .inner
            .config
            .store
            .delete_box_with_project(
                Some(&root),
                Some(session.project_id.as_ref()),
                scope.as_deref(),
                Some(&ctx.session_id),
                &key,
            )
            .await
            .map_err(|error| store_error(&error))?;
        if !deleted {
            return Err(ToolError::new(format!(
                "no live box `{key}` in root {root} or project {}",
                session.project_id
            )));
        }
        Ok(ToolResult::text(format!(
            "Box `{key}` deleted. The prompt index updates immediately."
        )))
    }
}
