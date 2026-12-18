//! Query-shaped `code_map` operations: `pack_task`, `communities`, `symbol`,
//! `expand`, `impact`, `connect`, `affected` and `trace`.

mod pack;
mod trace;

use std::path::Path;

use serde_json::{Map, Value, json};

use super::super::CodeMapTool;
use super::super::native_index::{native_impact, native_symbol, relative_scope, tree_root_for};
use super::super::precision::PrecisionMode;
use super::super::ripwire::{compact_ripwire_cli_output, find_ripwire_binary, trimmed_stderr};
use super::exec_batch::{
    extract_handle_from_find_symbol, format_fetch_body_json, format_find_symbol_json,
    resolve_direct_handle,
};
use super::mcp::{
    McpAttempt, add_fallback_metadata, finalize_precision, mcp_metadata, run_mcp_mode,
};
use crate::{ToolContext, ToolError, ToolResult};

pub(super) fn attempt_failure_info(
    attempt: Option<&McpAttempt>,
) -> (Option<String>, Option<String>) {
    match attempt {
        Some(McpAttempt::Ok(out)) => (
            Some("ripwire returned empty or unscoped output".to_string()),
            trimmed_stderr(&out.stderr),
        ),
        Some(McpAttempt::Fallback { error, stderr }) => {
            (Some(error.clone()), trimmed_stderr(stderr))
        }
        Some(McpAttempt::CliOnly { stderr }) => (
            Some("ripwire binary does not support MCP".to_string()),
            trimmed_stderr(stderr),
        ),
        None => (None, None),
    }
}

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_symbol(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "symbol",
            "find_symbol",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && let Some(formatted) =
                format_find_symbol_json(ctx, &root, rel_scope.as_deref(), query, &out.text, limit)
        {
            let metadata = mcp_metadata("symbol", &out.stderr, &json!({ "query": query }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "symbol",
                query,
                precision,
                used_scip,
                formatted,
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, matches) = native_symbol(ctx, target_path, query, limit)?;
        let mut metadata = json!({
            "operation": "symbol",
            "engine": "native",
            "query": query,
            "matches": matches,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(finalize_precision(
            ctx,
            target_path,
            "symbol",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    async fn resolve_expand_handle(
        ctx: &ToolContext,
        root: &Path,
        rel_scope: Option<&str>,
        query: &str,
        precision: PrecisionMode,
    ) -> Result<(Option<String>, Option<String>, Option<String>), ToolError> {
        if let Some(h) = resolve_direct_handle(query, rel_scope) {
            return Ok((Some(h), None, None));
        }
        let (sym_attempt, _) = run_mcp_mode(
            ctx,
            root,
            precision,
            "expand",
            "find_symbol",
            &json!({ "path": root, "symbol": query, "limit": 5 }),
        )
        .await?;
        match sym_attempt {
            Some(McpAttempt::Ok(ref sym_out)) => Ok((
                extract_handle_from_find_symbol(&sym_out.text, rel_scope),
                None,
                None,
            )),
            other => {
                let (f, e) = attempt_failure_info(other.as_ref());
                Ok((None, f, e))
            }
        }
    }

    pub(in crate::code_map) async fn execute_expand(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        compress: bool,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);
        let (handle, mut last_failure, mut last_stderr) =
            Self::resolve_expand_handle(ctx, &root, rel_scope.as_deref(), query, precision).await?;

        if let Some(h) = handle {
            let mut args = Map::new();
            args.insert("path".to_string(), json!(root));
            args.insert("handle".to_string(), json!(h));
            if let Some(s) = start_line {
                args.insert("start_line".to_string(), json!(s));
            }
            if let Some(e) = end_line {
                args.insert("end_line".to_string(), json!(e));
            }

            let (body_attempt, used_scip) = run_mcp_mode(
                ctx,
                &root,
                precision,
                "expand",
                "fetch_body",
                &Value::Object(args),
            )
            .await?;
            if let Some(McpAttempt::Ok(out)) = &body_attempt
                && let Some((formatted, file_rel)) =
                    format_fetch_body_json(ctx, &root, &out.text, compress)
            {
                let metadata = mcp_metadata(
                    "expand",
                    &out.stderr,
                    &json!({ "query": query, "file": file_rel, "compress": compress }),
                );
                return Ok(finalize_precision(
                    ctx,
                    target_path,
                    "expand",
                    query,
                    precision,
                    used_scip,
                    formatted,
                    metadata,
                )
                .await);
            }
            let (f, e) = attempt_failure_info(body_attempt.as_ref());
            if f.is_some() {
                last_failure = f;
            }
            if e.is_some() {
                last_stderr = e;
            }
        }

        let (mut text, file_rel) = super::super::native_index::native_expand(
            ctx,
            target_path,
            query,
            start_line,
            end_line,
            compress,
        )?;
        let mut metadata = json!({
            "operation": "expand",
            "engine": "native",
            "query": query,
            "file": file_rel,
            "compress": compress,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            last_failure,
            last_stderr,
        );
        Ok(finalize_precision(
            ctx,
            target_path,
            "expand",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    pub(in crate::code_map) async fn execute_impact(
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
            "impact",
            "impact",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let metadata = mcp_metadata("impact", &out.stderr, &json!({ "query": query }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "impact",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, dependents) = native_impact(ctx, target_path, query, limit)?;
        let mut metadata = json!({
            "operation": "impact",
            "engine": "native",
            "query": query,
            "dependents": dependents,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(finalize_precision(
            ctx,
            target_path,
            "impact",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }
}
