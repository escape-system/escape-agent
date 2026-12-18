use std::path::Path;

use ignore::WalkBuilder;
use serde_json::{Map, Value, json};
use tokio::process::Command;

use super::super::super::CodeMapTool;
use super::super::super::files::{read_bounded_file, relative_to};
use super::super::super::native_index::{native_symbol, tree_root_for};
use super::super::super::precision::PrecisionMode;
use super::super::super::ripwire::{compact_ripwire_cli_output, find_ripwire_binary};
use super::super::exec_query::attempt_failure_info;
use super::super::mcp::{
    McpAttempt, add_fallback_metadata, finalize_precision, mcp_metadata, record_scip_meta,
    run_mcp_mode,
};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_owners(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        args.insert("limit".to_string(), json!(limit));
        if let Some(sym) = query.map(str::trim).filter(|s| !s.is_empty()) {
            args.insert("symbol".to_string(), json!(sym));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "owners",
            "owners",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("owners", &out.stderr, &json!({}));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let git_target = if target_path.exists() {
            relative_to(&root, target_path)
        } else {
            ".".to_string()
        };
        let mut cmd = Command::new("git");
        crate::code_map::files::harden_git_tokio_command(&mut cmd);
        cmd.arg("-C").arg(&root).args([
            "shortlog",
            "-sne",
            "--no-merges",
            "HEAD",
            "--",
            &git_target,
        ]);
        let mut out = match cmd.output().await {
            Ok(res) if res.status.success() => {
                let txt = String::from_utf8_lossy(&res.stdout);
                let lines: Vec<&str> = txt.lines().take(limit).collect();
                if lines.is_empty() {
                    format!("No git authorship history for {git_target}.")
                } else {
                    format!(
                        "Owners for {git_target} (git shortlog):\n{}",
                        lines.join("\n")
                    )
                }
            }
            _ => format!("Git authorship unavailable for {git_target}."),
        };
        let mut metadata = json!({
            "operation": "owners",
            "engine": "native",
            "target": git_target,
        });
        add_fallback_metadata(
            &mut out,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(out).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_mentions(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "mentions",
            "mentions",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("mentions", &out.stderr, &json!({ "query": query }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, hits) = native_markdown_mentions(ctx, &root, query, limit)?;
        let mut metadata = json!({
            "operation": "mentions",
            "engine": "native",
            "query": query,
            "matches": hits,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_whereis(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "whereis",
            "whereis",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let metadata = mcp_metadata("whereis", &out.stderr, &json!({ "query": query }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "whereis",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (sym_text, sym_hits) = native_symbol(ctx, target_path, query, limit)?;
        let ref_res = Self::execute_references_native(ctx, target_path, query, limit)?;
        let mut combined = format!(
            "Definitions:\n{sym_text}\n\nReferences:\n{}",
            ref_res.output.unwrap_or_default()
        );
        let mut metadata = json!({
            "operation": "whereis",
            "engine": "native",
            "query": query,
            "definitions": sym_hits,
        });
        add_fallback_metadata(
            &mut combined,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(combined).with_metadata(metadata))
    }
}

fn native_markdown_mentions(
    ctx: &ToolContext,
    root: &Path,
    symbol: &str,
    limit: usize,
) -> Result<(String, usize), ToolError> {
    let needle = format!("`{symbol}`");
    let include_gitignored = crate::search_defaults::code_intel_include_gitignored();
    let include_hidden = crate::search_defaults::include_hidden();
    let walker = WalkBuilder::new(root)
        .standard_filters(!include_gitignored)
        .hidden(!include_hidden)
        .parents(true)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"))
        .build();
    let mut hits = Vec::new();
    for entry in walker {
        if let Some(ref cancel) = ctx.cancel
            && cancel.is_cancelled()
        {
            return Err(ToolError::new("Tool execution cancelled"));
        }
        let Ok(entry) = entry else { continue };
        let p = entry.path();
        if !p.is_file() || p.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Ok(text) = read_bounded_file(p) else {
            continue;
        };
        let rel = relative_to(&ctx.directory, p);
        for (idx, line) in text.lines().enumerate() {
            if line.contains(&needle) {
                hits.push(format!("  {rel}:{:<4} {}", idx + 1, line.trim()));
                if hits.len() >= limit {
                    break;
                }
            }
        }
        if hits.len() >= limit {
            break;
        }
    }
    let total = hits.len();
    let out = if hits.is_empty() {
        format!("No Markdown backtick mentions found for `{symbol}`.")
    } else {
        format!(
            "Markdown mentions for `{symbol}` ({total} hits):\n{}",
            hits.join("\n")
        )
    };
    Ok((out, total))
}
