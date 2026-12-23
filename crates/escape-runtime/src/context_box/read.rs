use std::fmt::Write as _;

use escape_store::BOX_SCOPES;
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::BOX_READ_CHUNK;
use super::parse::{load_session_info, optional_bool, optional_enum, required_str, store_error};
use super::render::box_badge;

pub(super) struct BoxReadTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for BoxReadTool {
    fn name(&self) -> &'static str {
        "box_read"
    }

    fn description(&self) -> &'static str {
        "Read a context box by key. Checks caller `session` scope, then shared `tree` scope, then cross-session `project` scope unless `scope` is specified. Returns chunks of at most 20000 characters; use `offset`/`limit` or `tail=true` for larger boxes. Expired temporary boxes are hidden unless include_expired is set."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Box key inside this session or project."
                },
                "scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Read specifically from `tree`, caller `session`, or `project` scope."
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Character offset of the first returned character (default 0)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Maximum characters to return (0 or omitted uses default/cap 20000)."
                },
                "tail": {
                    "type": "boolean",
                    "description": "When true, read the last `limit` characters instead of starting from `offset`."
                },
                "include_expired": {
                    "type": "boolean",
                    "description": "Read a temporary box that a compaction expired."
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
        let include_expired = optional_bool(&input, "include_expired")?.unwrap_or(false);
        let tail = optional_bool(&input, "tail")?.unwrap_or(false);
        let offset = input
            .get("offset")
            .and_then(Value::as_u64)
            .map_or(0, |value| usize::try_from(value).unwrap_or(usize::MAX));
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .filter(|value| *value > 0)
            .map_or(BOX_READ_CHUNK, |value| {
                usize::try_from(value).unwrap_or(BOX_READ_CHUNK)
            })
            .clamp(1, BOX_READ_CHUNK);
        let session = load_session_info(&self.runtime, &ctx.session_id).await?;
        let root = self.runtime.box_root(&ctx.session_id).await?;
        let store = &self.runtime.inner.config.store;
        let Some(box_value) = store
            .get_box_with_project(
                Some(&root),
                Some(session.project_id.as_ref()),
                scope.as_deref(),
                Some(&ctx.session_id),
                &key,
                include_expired,
            )
            .await
            .map_err(|error| store_error(&error))?
        else {
            let expired = store
                .get_box_with_project(
                    Some(&root),
                    Some(session.project_id.as_ref()),
                    scope.as_deref(),
                    Some(&ctx.session_id),
                    &key,
                    true,
                )
                .await
                .map_err(|error| store_error(&error))?
                .is_some();
            return Err(ToolError::new(if expired {
                format!(
                    "box `{key}` was expired by a compaction; set include_expired or revive with box_meta"
                )
            } else {
                format!(
                    "no box `{key}` in root {root} or project {}; call box_list",
                    session.project_id
                )
            }));
        };
        let content = box_value
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let total = content.chars().count();
        let start = if tail {
            total.saturating_sub(limit)
        } else {
            offset.min(total)
        };
        let chunk: String = content.chars().skip(start).take(limit).collect();
        let end = start + chunk.chars().count();
        let kind = box_value
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("stable");
        let box_scope = box_value
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("tree");
        let badge = box_badge(box_scope, kind);
        let mut out =
            format!("box `{key}` {badge} {total} chars, showing {start}..{end}\n\n{chunk}");
        if end < total {
            let _ = write!(
                out,
                "\n\n[{} chars remain; call box_read with offset={end}]",
                total - end
            );
        }
        Ok(ToolResult::text(out).with_metadata(json!({
            "key": key,
            "scope": box_scope,
            "kind": kind,
            "size": total,
            "offset": start,
            "returned": end - start,
            "revision": box_value.get("revision").cloned().unwrap_or(Value::Null),
        })))
    }
}
