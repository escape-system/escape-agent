use std::path::Path;

use serde_json::json;

use super::super::super::CodeMapTool;
use super::super::super::native_index::{
    native_affected, native_connect, native_trace, tree_root_for,
};
use super::super::super::precision::{PrecisionMode, append_lsp_precision};
use super::super::super::ripwire::{compact_ripwire_cli_output, find_ripwire_binary};
use super::super::exec_batch::{detect_git_changed_csv, parse_connect_endpoints_list};
use super::super::mcp::{
    McpAttempt, add_fallback_metadata, build_mcp_result, finalize_precision, mcp_metadata,
    record_scip_meta, run_mcp_mode,
};
use super::attempt_failure_info;
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_connect(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        depth: Option<usize>,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let endpoints = parse_connect_endpoints_list(query);
        if endpoints.len() < 2 {
            return Err(ToolError::new(
                "Operation 'connect' requires 2..16 symbol endpoints in `query`, e.g. `A -> B` or `A, B, C`",
            ));
        }
        let from = endpoints[0].clone();
        let to = endpoints[1].clone();

        let root = tree_root_for(ctx, target_path);
        let mut args = json!({ "path": root, "symbols": endpoints });
        if let Some(radius) = depth {
            args["radius"] = json!(radius.clamp(1, 12));
        }
        let (attempt, used_scip) =
            run_mcp_mode(ctx, &root, precision, "connect", "connect", &args).await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata(
                "connect",
                &out.stderr,
                &json!({ "from": from, "to": to, "symbols": endpoints }),
            );
            let mut text = compact_ripwire_cli_output(&out.text);
            record_scip_meta(&mut metadata, precision, used_scip);
            append_lsp_precision(
                ctx,
                target_path,
                "connect",
                &from,
                precision,
                &mut text,
                &mut metadata,
            )
            .await;
            if to != from {
                let mut second_meta = json!({});
                append_lsp_precision(
                    ctx,
                    target_path,
                    "connect",
                    &to,
                    precision,
                    &mut text,
                    &mut second_meta,
                )
                .await;
            }
            return Ok(ToolResult::text(text).with_metadata(metadata));
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, hops) = native_connect(ctx, target_path, &from, &to)?;
        let mut metadata = json!({
            "operation": "connect",
            "engine": "native",
            "from": from,
            "to": to,
            "hops": hops,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        record_scip_meta(&mut metadata, precision, false);
        append_lsp_precision(
            ctx,
            target_path,
            "connect",
            &from,
            precision,
            &mut text,
            &mut metadata,
        )
        .await;
        if to != from {
            let mut second_meta = json!({});
            append_lsp_precision(
                ctx,
                target_path,
                "connect",
                &to,
                precision,
                &mut text,
                &mut second_meta,
            )
            .await;
        }
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_affected(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let seed_csv = match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => q.to_string(),
            None => detect_git_changed_csv(&root).await,
        };

        if seed_csv.is_empty() {
            return Ok(ToolResult::text(
                "No modified git files detected; pass comma-separated changed file paths or symbols in `query`.",
            )
            .with_metadata(json!({
                "operation": "affected",
                "engine": "native",
                "tests": 0,
            })));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "affected",
            "affected",
            &json!({ "path": root, "files": seed_csv }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut res = build_mcp_result(
                "affected",
                compact_ripwire_cli_output(&out.text),
                &out.stderr,
                &json!({ "seeds": seed_csv }),
            );
            if let Some(meta) = res.metadata.as_mut() {
                record_scip_meta(meta, precision, used_scip);
            }
            return Ok(res);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, tests) = native_affected(ctx, target_path, &seed_csv, limit)?;
        let mut metadata = json!({
            "operation": "affected",
            "engine": "native",
            "seeds": seed_csv,
            "tests": tests,
        });
        record_scip_meta(&mut metadata, precision, false);
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_trace(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        max_tokens: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "trace",
            "from_trace",
            &json!({ "path": root, "trace": query, "budget_tokens": max_tokens }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let metadata =
                mcp_metadata("trace", &out.stderr, &json!({ "token_budget": max_tokens }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "trace",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, resolved) = native_trace(ctx, target_path, query, max_tokens)?;
        let mut metadata = json!({
            "operation": "trace",
            "engine": "native",
            "resolved": resolved,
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
            "trace",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }
}
