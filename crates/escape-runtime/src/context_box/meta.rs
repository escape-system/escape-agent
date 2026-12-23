use escape_config::Effect as ConfigEffect;
use escape_store::{BOX_SCOPES, BoxMetaPatch, StoreError};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::parse::{
    load_session_info, optional_bool, optional_enum, optional_i64, optional_str,
    optional_string_array, required_str, store_error,
};
use super::render::box_summary;

pub(super) struct BoxMetaTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for BoxMetaTool {
    fn name(&self) -> &'static str {
        "box_meta"
    }

    fn description(&self) -> &'static str {
        "Update a context box's metadata or lifecycle without rewriting content: switch `kind` (`stable` <-> `temporary`), move `scope` (`session` <-> `tree` <-> `project`), rename (`new_key`), edit `title`/`description`/`tags`, or `revive` an expired temporary box."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Current box key."
                },
                "scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Current scope when disambiguating; defaults to caller `session`, then `tree`, then `project`."
                },
                "new_scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Move the box between private `session`, shared `tree`, and cross-session `project`."
                },
                "new_key": {
                    "type": "string",
                    "description": "Rename the box key."
                },
                "kind": {
                    "type": "string",
                    "enum": ["stable", "temporary"],
                    "description": "Change lifetime (`stable` or `temporary`)."
                },
                "title": {
                    "type": "string",
                    "description": "New short display title."
                },
                "description": {
                    "type": "string",
                    "description": "New one-line index description."
                },
                "tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Replace the box tags list."
                },
                "revive": {
                    "type": "boolean",
                    "description": "Clear `timeExpired` on an expired temporary box."
                },
                "expected_revision": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optimistic lock against current revision (0 or omitted disables lock)."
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
        let new_scope = optional_enum(
            &input,
            "new_scope",
            &BOX_SCOPES,
            "`new_scope` must be `tree`, `session`, or `project`",
        )?;
        let session = load_session_info(&self.runtime, &ctx.session_id).await?;
        let new_key = optional_str(&input, "new_key");
        if let Some(target_key) = new_key.as_deref() {
            let effect = self
                .runtime
                .stored_session_effect(&session, "box:write", target_key);
            if effect == ConfigEffect::Deny {
                return Err(ToolError::new(format!(
                    "box:write permission denied for target key `{target_key}`"
                )));
            }
        }
        let kind = optional_enum(
            &input,
            "kind",
            &escape_store::BOX_KINDS,
            "`kind` must be `stable` or `temporary`",
        )?;
        let tags = optional_string_array(&input, "tags")?;
        let revive = optional_bool(&input, "revive")?.unwrap_or(false);
        let expected_revision = optional_i64(&input, "expected_revision")?.filter(|rev| *rev > 0);
        let root = self.runtime.box_root(&ctx.session_id).await?;
        let updated = self
            .runtime
            .inner
            .config
            .store
            .update_box_meta(BoxMetaPatch {
                project_id: Some(session.project_id.to_string()),
                root_id: root,
                owner_session: ctx.session_id.clone(),
                scope,
                key,
                new_key,
                new_scope,
                kind,
                title: optional_str(&input, "title"),
                description: optional_str(&input, "description"),
                tags,
                revive,
                expected_revision,
            })
            .await
            .map_err(|error| match error {
                StoreError::Invalid(message) | StoreError::NotFound(message) => {
                    ToolError::new(message)
                }
                other => store_error(&other),
            })?;
        let next_key = updated
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let next_kind = updated
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("stable");
        let next_scope = updated
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("tree");
        let revision = updated.get("revision").and_then(Value::as_i64).unwrap_or(1);
        Ok(ToolResult::text(format!(
            "Box `{next_key}` updated [{next_kind}, {next_scope}], revision {revision}. The prompt index updates on the next turn."
        ))
        .with_metadata(json!({ "box": box_summary(&updated) })))
    }
}
