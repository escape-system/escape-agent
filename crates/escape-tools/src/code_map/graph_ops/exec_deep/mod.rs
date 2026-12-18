//! Deep-analysis `code_map` operations: `references`, `lego`, `slice`,
//! `cochange`, `doc_drift`, `flags` and `quality` (CLI + MCP variants).

mod quality;
mod references;

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::super::CodeMapTool;
use super::super::files::relative_to;
use super::super::native_index::{
    native_cochange, native_doc_drift, native_flags, native_lego, native_slice, tree_root_for,
};
use super::super::precision::PrecisionMode;
use super::super::ripwire::{compact_ripwire_cli_output, find_ripwire_binary};
use super::exec_query::attempt_failure_info;
use super::mcp::{
    McpAttempt, add_fallback_metadata, finalize_precision, mcp_metadata, record_scip_meta,
    run_mcp_mode,
};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_lego(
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
            "lego",
            "lego",
            &json!({ "path": root, "type": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let metadata = mcp_metadata("lego", &out.stderr, &json!({ "query": query }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "lego",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, implementors) = native_lego(ctx, target_path, query, limit)?;
        let mut metadata = json!({
            "operation": "lego",
            "engine": "native",
            "query": query,
            "implementors": implementors,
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
            "lego",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    pub(in crate::code_map) async fn execute_slice(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        var: Option<&str>,
        flow: Option<&str>,
        depth: Option<usize>,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        args.insert("symbol".to_string(), json!(query));
        if let Some(v) = var.map(str::trim).filter(|s| !s.is_empty()) {
            args.insert("var".to_string(), json!(v));
        }
        if let Some(f) = flow.map(str::trim).filter(|s| !s.is_empty()) {
            args.insert("flow".to_string(), json!(f));
        }
        if let Some(d) = depth {
            args.insert("depth".to_string(), json!(d.clamp(1, 32)));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "slice",
            "slice",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut extra = json!({ "query": query });
            if let Some(v) = var {
                extra["var"] = json!(v);
            }
            if let Some(f) = flow {
                extra["flow"] = json!(f);
            }
            let metadata = mcp_metadata("slice", &out.stderr, &extra);
            return Ok(finalize_precision(
                ctx,
                target_path,
                "slice",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, hits) =
            native_slice(ctx, target_path, query, var, flow, depth.unwrap_or(8))?;
        let mut metadata = json!({
            "operation": "slice",
            "engine": "native",
            "query": query,
            "hits": hits,
        });
        if let Some(v) = var {
            metadata["var"] = json!(v);
        }
        if let Some(f) = flow {
            metadata["flow"] = json!(f);
        }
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
            "slice",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    pub(in crate::code_map) async fn execute_cochange(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let q_file = query.map(str::trim).filter(|s| !s.is_empty());
        let (mcp_file, native_target): (String, PathBuf) = if let Some(q) = q_file {
            let candidate = ctx.directory.join(q);
            let resolved = if candidate.exists() {
                candidate
            } else {
                root.join(q)
            };
            (q.to_string(), resolved)
        } else if target_path.is_file() {
            (relative_to(&root, target_path), target_path.to_path_buf())
        } else {
            return Err(ToolError::new(
                "Operation 'cochange' requires a target file via `path` or `query`.",
            ));
        };

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "cochange",
            "cochange",
            &json!({ "path": root, "file": mcp_file, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("cochange", &out.stderr, &json!({ "file": mcp_file }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, partners) = native_cochange(ctx, &native_target, limit);
        let mut metadata = json!({
            "operation": "cochange",
            "engine": "native",
            "file": mcp_file,
            "partners": partners,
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

    pub(in crate::code_map) async fn execute_doc_drift(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let filter = query.map(str::trim).filter(|s| !s.is_empty());
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        args.insert("limit".to_string(), json!(limit));
        if let Some(k) = filter {
            args.insert("kind".to_string(), json!(k));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "doc_drift",
            "doc_drift",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("doc_drift", &out.stderr, &json!({}));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, findings) = native_doc_drift(ctx, target_path, filter, limit)?;
        let mut metadata = json!({
            "operation": "doc_drift",
            "engine": "native",
            "findings": findings,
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

    pub(in crate::code_map) async fn execute_flags(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let filter = query.map(str::trim).filter(|s| !s.is_empty());
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        args.insert("limit".to_string(), json!(limit));
        if let Some(k) = filter {
            args.insert("kind".to_string(), json!(k));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "flags",
            "flags",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("flags", &out.stderr, &json!({}));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, gates) = native_flags(ctx, target_path, filter, limit)?;
        let mut metadata = json!({
            "operation": "flags",
            "engine": "native",
            "gates": gates,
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
}
