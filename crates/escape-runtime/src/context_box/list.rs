use std::fmt::Write as _;

use escape_config::Effect as ConfigEffect;
use escape_store::{BOX_SCOPES, BoxQuery};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::BOX_INDEX_MAX;
use super::parse::{load_session_info, optional_bool, optional_enum, optional_str, store_error};
use super::render::{box_badge, box_summary, one_line};

pub(super) struct BoxListTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for BoxListTool {
    fn name(&self) -> &'static str {
        "box_list"
    }

    fn description(&self) -> &'static str {
        "List context boxes visible to this session (`tree` shared across the tree, `session` private scratchpad, or `project` durable across sessions in this project). Content is omitted; call box_read or box_search."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Filter by visibility scope (`tree`, `session`, or `project`)."
                },
                "kind": {
                    "type": "string",
                    "enum": ["stable", "temporary"],
                    "description": "Only boxes of this kind."
                },
                "prefix": {
                    "type": "string",
                    "description": "Only boxes whose key starts with this prefix."
                },
                "tag": {
                    "type": "string",
                    "description": "Only boxes tagged with this exact tag."
                },
                "cursor": {
                    "type": "string",
                    "description": "Pagination cursor returned as `nextCursor` by an earlier box_list call."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 200,
                    "description": "Maximum boxes to return (default 100, cap 200)."
                },
                "include_expired": {
                    "type": "boolean",
                    "description": "Include temporary boxes expired by a compaction (default false)."
                }
            }
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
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
        let include_expired = optional_bool(&input, "include_expired")?.unwrap_or(false);
        let prefix = optional_str(&input, "prefix");
        let tag = optional_str(&input, "tag");
        let cursor = optional_str(&input, "cursor");
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(BOX_INDEX_MAX, |value| {
                usize::try_from(value).unwrap_or(BOX_INDEX_MAX)
            })
            .clamp(1, 200);
        let session = load_session_info(&self.runtime, &ctx.session_id).await?;
        let root = self.runtime.box_root(&ctx.session_id).await?;
        let page = self
            .runtime
            .inner
            .config
            .store
            .list_boxes(BoxQuery {
                project_id: Some(session.project_id.to_string()),
                root_id: root.clone(),
                scope: scope.clone(),
                session_id: Some(ctx.session_id.clone()),
                kind,
                prefix,
                tag,
                cursor,
                include_expired,
                limit,
            })
            .await
            .map_err(|error| store_error(&error))?;
        let visible: Vec<&Value> = page
            .items
            .iter()
            .filter(|item| {
                let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
                self.runtime
                    .stored_session_effect(&session, "box:read", key)
                    != ConfigEffect::Deny
            })
            .collect();
        let summaries: Vec<Value> = visible.iter().map(|item| box_summary(item)).collect();
        let header_scope = if scope.as_deref() == Some("project") {
            format!("project {}", session.project_id)
        } else {
            format!("root {root}")
        };
        let out = format_box_list_output(
            &header_scope,
            &visible,
            page.has_more,
            page.next_cursor.as_deref(),
        );
        let mut metadata = json!({
            "boxes": summaries,
            "hasMore": page.has_more,
        });
        if let Some(next_cursor) = page.next_cursor {
            metadata["nextCursor"] = Value::String(next_cursor);
        }
        Ok(ToolResult::text(out).with_metadata(metadata))
    }
}

fn format_box_list_output(
    header_scope: &str,
    visible: &[&Value],
    has_more: bool,
    next_cursor: Option<&str>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{header_scope}: {} box(es)", visible.len());
    if has_more {
        if let Some(next_cursor) = next_cursor {
            let _ = writeln!(
                out,
                "(more boxes exist than are listed; pass cursor={next_cursor:?} to continue)"
            );
        } else {
            out.push_str("(more boxes exist than are listed)\n");
        }
    }
    for item in visible {
        let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("stable");
        let item_scope = item.get("scope").and_then(Value::as_str).unwrap_or("tree");
        let badge = box_badge(item_scope, kind);
        let size = item.get("size").and_then(Value::as_u64).unwrap_or(0);
        let revision = item.get("revision").and_then(Value::as_i64).unwrap_or(1);
        let expired = item
            .get("timeExpired")
            .map_or(String::new(), |_| " [expired]".to_owned());
        let note = item
            .get("description")
            .or_else(|| item.get("title"))
            .and_then(Value::as_str)
            .map(one_line)
            .filter(|note| !note.is_empty())
            .map(|note| format!(" — {note}"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "- {badge} {key} ({size} chars, rev {revision}){expired}{note}"
        );
    }
    out
}
