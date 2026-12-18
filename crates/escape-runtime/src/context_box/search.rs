use std::fmt::Write as _;

use escape_config::Effect as ConfigEffect;
use escape_store::{BOX_SCOPES, BoxSearchQuery};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::parse::{
    load_session_info, optional_bool, optional_enum, optional_str, required_str, store_error,
};
use super::render::{box_badge, box_summary};

pub(super) struct BoxSearchTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for BoxSearchTool {
    fn name(&self) -> &'static str {
        "box_search"
    }

    fn description(&self) -> &'static str {
        "Search context boxes visible to this session (`tree` + caller `session` + `project`) by case-insensitive substring across key, title, description, tags, and content. Returns matching keys, line/charOffset (for `box_read`), and bounded snippets."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Substring to search for (case-insensitive)."
                },
                "scope": {
                    "type": "string",
                    "enum": ["tree", "session", "project"],
                    "description": "Restrict search to `tree`, `session`, or `project`."
                },
                "kind": {
                    "type": "string",
                    "enum": ["stable", "temporary"],
                    "description": "Restrict search to one kind."
                },
                "prefix": {
                    "type": "string",
                    "description": "Restrict to keys starting with this prefix."
                },
                "tag": {
                    "type": "string",
                    "description": "Restrict to boxes containing this exact tag."
                },
                "include_expired": {
                    "type": "boolean",
                    "description": "Also search expired temporary boxes (default false)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "description": "Maximum hits to return (default 20, cap 50)."
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let query = required_str(&input, "query")?;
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
        let prefix = optional_str(&input, "prefix");
        let tag = optional_str(&input, "tag");
        let include_expired = optional_bool(&input, "include_expired")?.unwrap_or(false);
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(20, |value| usize::try_from(value).unwrap_or(20))
            .clamp(1, 50);

        let session = load_session_info(&self.runtime, &ctx.session_id).await?;
        let root = self.runtime.box_root(&ctx.session_id).await?;
        let hits = self
            .runtime
            .inner
            .config
            .store
            .search_boxes(BoxSearchQuery {
                project_id: Some(session.project_id.to_string()),
                root_id: root.clone(),
                scope: scope.clone(),
                session_id: Some(ctx.session_id.clone()),
                kind,
                prefix,
                tag,
                include_expired,
                query: query.clone(),
                limit,
            })
            .await
            .map_err(|error| store_error(&error))?;

        let mut summaries = Vec::new();
        let mut out = String::new();
        for hit in &hits {
            let key = hit.get("key").and_then(Value::as_str).unwrap_or_default();
            let effect = self
                .runtime
                .stored_session_effect(&session, "box:read", key);
            if effect == ConfigEffect::Deny {
                continue;
            }
            let summary = box_summary(hit);
            summaries.push(summary);
            let kind = hit.get("kind").and_then(Value::as_str).unwrap_or("stable");
            let box_scope = hit.get("scope").and_then(Value::as_str).unwrap_or("tree");
            let badge = box_badge(box_scope, kind);
            let count = hit.get("matchCount").and_then(Value::as_u64).unwrap_or(1);
            let match_in = hit
                .get("matchIn")
                .and_then(Value::as_str)
                .unwrap_or("content");
            if effect == ConfigEffect::Ask {
                let _ = writeln!(
                    out,
                    "- {badge} {key} (match in {match_in}; snippet redacted pending box:read permission — call box_read)"
                );
                continue;
            }
            let location = match (
                hit.get("line").and_then(Value::as_u64),
                hit.get("charOffset").and_then(Value::as_u64),
            ) {
                (Some(line), Some(offset)) => {
                    format!(", line {line}, offset {offset}")
                }
                _ => String::new(),
            };
            let snippet = hit
                .get("snippet")
                .and_then(Value::as_str)
                .map(|text| format!("\n  {text}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "- {badge} {key} ({count} match(es) in {match_in}{location}){snippet}"
            );
        }
        let header = format!("root {root}: {} match(es) for {query:?}\n", summaries.len());
        let full = if out.is_empty() {
            format!("{header}(no matching readable boxes)")
        } else {
            format!("{header}{out}")
        };
        Ok(ToolResult::text(full).with_metadata(json!({ "boxes": summaries })))
    }
}
