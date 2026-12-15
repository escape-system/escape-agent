//! `batch` operation plus the shared parsing/formatting helpers it uses
//! (batch items, handles, connect endpoints, ripwire JSON/XML projections).

mod format;
mod item;

use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Value, json};

use super::super::CodeMapTool;
use super::super::native_index::{
    native_affected, native_cochange, native_communities, native_connect, native_doc_drift,
    native_expand, native_flags, native_impact, native_lego, native_map, native_pack_task,
    native_slice, native_symbol, native_trace, tree_root_for,
};
use super::super::ripwire::compact_ripwire_cli_output;
use super::mcp::{McpAttempt, build_mcp_result, run_mcp};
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
        compress: bool,
    ) -> Result<ToolResult, ToolError> {
        if queries.is_empty() || queries.len() > 16 {
            return Err(ToolError::new(
                "`queries` must contain between 1 and 16 entries for operation 'batch'",
            ));
        }

        let parsed: Vec<BatchItem> = queries
            .iter()
            .map(|raw| parse_batch_item(raw))
            .collect::<Result<Vec<_>, _>>()?;

        let root = tree_root_for(ctx, target_path);
        if parsed.iter().all(BatchItem::supports_mcp_batch) {
            let mcp_queries: Vec<Value> =
                parsed.iter().map(|item| item.to_mcp_json(limit)).collect();
            if let Some(McpAttempt::Ok(out)) = run_mcp(
                ctx,
                &root,
                "batch",
                "batch",
                &json!({ "path": root, "queries": mcp_queries }),
            )
            .await?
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

        // Mixed or unsupported batch verbs execute individually (MCP-first where supported,
        // otherwise native) so unsupported sub-verbs never emit `ok="0"` errors.
        let mut combined = String::from("<batch>\n");
        let per_budget = (max_tokens / queries.len().max(1)).max(250);
        let mut any_mcp = false;
        let mut any_native = false;
        for (idx, item) in parsed.iter().enumerate() {
            let (section, used_mcp) =
                execute_batch_item(ctx, target_path, &root, item, per_budget, limit, compress)
                    .await?;
            if used_mcp {
                any_mcp = true;
            } else {
                any_native = true;
            }
            let _ = writeln!(
                combined,
                "<q i=\"{idx}\" verb=\"{}\">\n{}\n</q>",
                item.verb, section
            );
        }
        combined.push_str("</batch>");

        let engine = match (any_mcp, any_native) {
            (true, false) => "ripwire",
            (true, true) => "mixed",
            _ => "native",
        };
        Ok(ToolResult::text(combined).with_metadata(json!({
            "operation": "batch",
            "engine": engine,
            "count": queries.len(),
        })))
    }
}

async fn execute_batch_item(
    ctx: &ToolContext,
    target_path: &Path,
    root: &Path,
    item: &BatchItem,
    per_budget: usize,
    limit: usize,
    compress: bool,
) -> Result<(String, bool), ToolError> {
    if item.supports_mcp_batch()
        && let Some(McpAttempt::Ok(out)) = run_mcp(
            ctx,
            root,
            "batch",
            "batch",
            &json!({ "path": root, "queries": [item.to_mcp_json(limit)] }),
        )
        .await?
        && !out.text.trim().is_empty()
        && !out.text.contains("ok=\"0\"")
    {
        return Ok((compact_ripwire_cli_output(&out.text), true));
    }

    if let Some((verb, args)) = direct_mcp_batch_call(root, item, per_budget, limit).await
        && let Some(McpAttempt::Ok(out)) = run_mcp(ctx, root, "batch", verb, &args).await?
        && !out.text.trim().is_empty()
    {
        return Ok((compact_ripwire_cli_output(&out.text), true));
    }

    let section =
        execute_native_batch_item(ctx, target_path, root, item, per_budget, limit, compress)
            .await?;
    Ok((section, false))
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
        "connect" => {
            let endpoints = parse_connect_endpoints_list(&item.arg);
            (endpoints.len() >= 2)
                .then(|| ("connect", json!({ "path": root, "symbols": endpoints })))
        }
        _ => None,
    }
}

async fn execute_native_batch_item(
    ctx: &ToolContext,
    target_path: &Path,
    root: &Path,
    item: &BatchItem,
    per_budget: usize,
    limit: usize,
    compress: bool,
) -> Result<String, ToolError> {
    match item.verb.as_str() {
        "find_symbol" | "symbol" => {
            native_symbol(ctx, target_path, &item.arg, limit).map(|(s, _)| s)
        }
        "impact" => native_impact(ctx, target_path, &item.arg, limit).map(|(s, _)| s),
        "uses" | "references" | "find_referencing_symbols" => {
            CodeMapTool::execute_references_native(ctx, target_path, &item.arg, limit)
                .map(|r| r.output.unwrap_or_default())
        }
        "for" | "map" => {
            native_map(ctx, target_path, &item.arg, None, per_budget, limit).map(|(s, _, _)| s)
        }
        "explore" | "pack_task" => {
            native_pack_task(ctx, target_path, &item.arg, per_budget, limit).map(|(s, _)| s)
        }
        "expand" | "fetch_body" => {
            native_expand(ctx, target_path, &item.arg, None, None, compress).map(|(s, _)| s)
        }
        "connect" | "path_between" => {
            let (a, b) = parse_connect_endpoints(&item.arg).ok_or_else(|| {
                ToolError::new(format!("Invalid connect pair in batch: '{}'", item.arg))
            })?;
            native_connect(ctx, target_path, &a, &b).map(|(s, _)| s)
        }
        "affected" => {
            let csv = if item.arg.is_empty() {
                detect_git_changed_csv(root).await
            } else {
                item.arg.clone()
            };
            native_affected(ctx, target_path, &csv, limit).map(|(s, _)| s)
        }
        "trace" | "from_trace" => {
            native_trace(ctx, target_path, &item.arg, per_budget).map(|(s, _)| s)
        }
        "communities" => {
            let filter = (!item.arg.is_empty()).then_some(item.arg.as_str());
            native_communities(ctx, target_path, filter, limit).map(|(s, _)| s)
        }
        "lego" => native_lego(ctx, target_path, &item.arg, limit).map(|(s, _)| s),
        "slice" => native_slice(ctx, target_path, &item.arg, None, None, 8).map(|(s, _)| s),
        "cochange" => Ok(native_cochange(ctx, &root.join(&item.arg), limit).0),
        "doc_drift" => native_doc_drift(
            ctx,
            target_path,
            (!item.arg.is_empty()).then_some(item.arg.as_str()),
            limit,
        )
        .map(|(s, _)| s),
        "flags" => native_flags(
            ctx,
            target_path,
            (!item.arg.is_empty()).then_some(item.arg.as_str()),
            limit,
        )
        .map(|(s, _)| s),
        "grep" => CodeMapTool::execute_references_native(ctx, target_path, &item.arg, limit)
            .map(|r| r.output.unwrap_or_default()),
        other => Err(ToolError::new(format!("Unsupported batch verb '{other}'"))),
    }
}
