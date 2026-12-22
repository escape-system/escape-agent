//! `batch` operation powered exclusively by `ripwire`, plus shared parsing/formatting
//! helpers (batch items, handles, connect endpoints, ripwire JSON/XML projections).

mod format;
mod item;

use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};

use super::super::CodeMapTool;
use super::super::files::tree_root_for;
use super::super::ripwire::compact_ripwire_cli_output;
use super::exec_query::attempt_failure_info;
use super::mcp::{
    McpAttempt, build_mcp_result, require_ripwire_binary, ripwire_failure_error, run_mcp,
};
use crate::{ToolContext, ToolError, ToolResult};

pub(in crate::code_map) use format::extract_xml_attr;
pub(super) use format::{
    detect_git_changed_csv, extract_handle_from_find_symbol, format_fetch_body_json,
    format_find_symbol_json, format_grep_json, format_uses_xml, truncate_budget,
};
pub(super) use item::{
    BatchItem, parse_batch_item, parse_connect_endpoints, parse_connect_endpoints_list,
    resolve_direct_handle,
};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_batch(
        ctx: &ToolContext,
        target_path: &Path,
        queries: &[String],
        max_tokens: usize,
        limit: usize,
        _compress: bool,
    ) -> Result<ToolResult, ToolError> {
        if queries.is_empty() || queries.len() > 16 {
            return Err(ToolError::new(
                "`queries` must contain between 1 and 16 entries for operation 'batch'",
            ));
        }

        let _ = require_ripwire_binary(ctx, "batch").await?;
        let parsed: Vec<BatchItem> = queries
            .iter()
            .map(|raw| parse_batch_item(raw))
            .collect::<Result<Vec<_>, _>>()?;

        let root = tree_root_for(ctx, target_path);
        if parsed.iter().all(BatchItem::supports_mcp_batch) {
            let mcp_queries: Vec<Value> =
                parsed.iter().map(|item| item.to_mcp_json(limit)).collect();
            let attempt = run_mcp(
                ctx,
                &root,
                "batch",
                "batch",
                &json!({ "path": root, "queries": mcp_queries }),
            )
            .await?;
            if let McpAttempt::Ok(out) = &attempt
                && !out.text.trim().is_empty()
                && !out.text.contains("ok=\"0\"")
            {
                let compacted = compact_ripwire_cli_output(&out.text);
                return Ok(build_mcp_result(
                    "batch",
                    compacted,
                    &out.stderr,
                    &json!({ "count": queries.len() }),
                ));
            }
        }

        // Mixed or non-batch verbs dispatch individually against `ripwire --mcp`.
        let mut combined = String::from("<batch>\n");
        let per_budget = (max_tokens / queries.len().max(1)).max(250);
        for (idx, item) in parsed.iter().enumerate() {
            let section = execute_batch_item(ctx, &root, item, per_budget, limit).await?;
            let _ = writeln!(
                combined,
                "<q i=\"{idx}\" verb=\"{}\">\n{}\n</q>",
                item.verb, section
            );
        }
        combined.push_str("</batch>");

        Ok(ToolResult::text(combined).with_metadata(json!({
            "operation": "batch",
            "engine": "ripwire",
            "transport": "mcp",
            "count": queries.len(),
        })))
    }
}

async fn execute_batch_item(
    ctx: &ToolContext,
    root: &Path,
    item: &BatchItem,
    per_budget: usize,
    limit: usize,
) -> Result<String, ToolError> {
    if item.supports_mcp_batch() {
        let attempt = run_mcp(
            ctx,
            root,
            "batch",
            "batch",
            &json!({ "path": root, "queries": [item.to_mcp_json(limit)] }),
        )
        .await?;
        if let McpAttempt::Ok(out) = &attempt
            && !out.text.trim().is_empty()
            && !out.text.contains("ok=\"0\"")
        {
            return Ok(compact_ripwire_cli_output(&out.text));
        }
        let (f, e) = attempt_failure_info(&attempt);
        return Err(ripwire_failure_error("batch", f, e));
    }

    let Some((verb, args)) = direct_mcp_batch_call(root, item, per_budget, limit).await else {
        return Err(ToolError::new(format!(
            "Unsupported batch verb '{}'",
            item.verb
        )));
    };
    let attempt = run_mcp(ctx, root, "batch", verb, &args).await?;
    if let McpAttempt::Ok(out) = &attempt
        && !out.text.trim().is_empty()
    {
        return Ok(compact_ripwire_cli_output(&out.text));
    }
    let (f, e) = attempt_failure_info(&attempt);
    Err(ripwire_failure_error("batch", f, e))
}

async fn direct_mcp_batch_call(
    root: &Path,
    item: &BatchItem,
    per_budget: usize,
    limit: usize,
) -> Option<(&'static str, Value)> {
    match item.verb.as_str() {
        "explore" | "pack_task" => Some((
            "explore",
            json!({ "path": root, "task": item.arg, "budget_tokens": per_budget }),
        )),
        "from_trace" | "trace" => Some((
            "from_trace",
            json!({ "path": root, "trace": item.arg, "budget_tokens": per_budget }),
        )),
        "affected" => {
            let csv = if item.arg.is_empty() {
                detect_git_changed_csv(root).await
            } else {
                item.arg.clone()
            };
            (!csv.is_empty()).then(|| ("affected", json!({ "path": root, "files": csv })))
        }
        "whereis" => Some((
            "whereis",
            json!({ "path": root, "symbol": item.arg, "limit": limit }),
        )),
        "stray" | "stray_content" => {
            let mut args = serde_json::Map::new();
            args.insert("path".to_string(), json!(root));
            args.insert("limit".to_string(), json!(limit));
            if !item.arg.is_empty() {
                args.insert("kind".to_string(), json!(item.arg));
            }
            Some(("stray_content", Value::Object(args)))
        }
        "flags" => {
            let mut args = serde_json::Map::new();
            args.insert("path".to_string(), json!(root));
            args.insert("limit".to_string(), json!(limit));
            if !item.arg.is_empty() {
                args.insert("kind".to_string(), json!(item.arg));
            }
            Some(("flags", Value::Object(args)))
        }
        "doc_drift" => Some(("doc_drift", json!({ "path": root, "limit": limit }))),
        "communities" => {
            let mut args = serde_json::Map::new();
            args.insert("path".to_string(), json!(root));
            if !item.arg.is_empty() {
                args.insert("filter".to_string(), json!(item.arg));
            }
            Some(("communities", Value::Object(args)))
        }
        "connect" => {
            let endpoints = parse_connect_endpoints_list(&item.arg);
            (endpoints.len() >= 2)
                .then(|| ("connect", json!({ "path": root, "symbols": endpoints })))
        }
        _ => None,
    }
}
