//! Discovery, verification, and structural audit operations powered
//! exclusively by `ripwire` (`exemplar`, `owners`, `mentions`, `whereis`,
//! `stray`, `awareness`, `path_between`, `verify`).

mod owners;
mod verify;

use std::path::Path;

use serde_json::{Map, Value, json};

use super::super::CodeMapTool;
use super::super::files::tree_root_for;
use super::super::precision::{PrecisionMode, append_lsp_precision};
use super::super::ripwire::compact_ripwire_cli_output;
use super::exec_batch::{detect_git_changed_csv, parse_connect_endpoints, truncate_budget};
use super::exec_query::attempt_failure_info;
use super::mcp::{McpAttempt, mcp_metadata, record_scip_meta, ripwire_failure_error, run_mcp_mode};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_path_between(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let (from, to) = parse_connect_endpoints(query).ok_or_else(|| {
            ToolError::new(
                "Operation 'path_between' requires two symbol endpoints in `query`, e.g. `A -> B`",
            )
        })?;
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "path_between",
            "path_between",
            &json!({ "path": root, "from": from, "to": to }),
        )
        .await?;
        if let McpAttempt::Ok(out) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata(
                "path_between",
                &out.stderr,
                &json!({ "from": from, "to": to }),
            );
            let mut text = compact_ripwire_cli_output(&out.text);
            record_scip_meta(&mut metadata, precision, used_scip);
            append_lsp_precision(
                ctx,
                target_path,
                "path_between",
                &from,
                precision,
                &mut text,
                &mut metadata,
            )
            .await;
            return Ok(ToolResult::text(text).with_metadata(metadata));
        }
        let (failure, stderr) = attempt_failure_info(&attempt);
        Err(ripwire_failure_error("path_between", failure, stderr))
    }

    pub(in crate::code_map) async fn execute_awareness(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let q = query.map(str::trim).filter(|s| !s.is_empty());
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        args.insert("limit".to_string(), json!(limit));
        let seed_csv = if let Some(files) = q {
            args.insert("files".to_string(), json!(files));
            files.to_string()
        } else {
            let detected = detect_git_changed_csv(&root).await;
            if !detected.is_empty() {
                args.insert("files".to_string(), json!(detected));
            }
            detected
        };

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "awareness",
            "situational_awareness",
            &Value::Object(args),
        )
        .await?;
        if let McpAttempt::Ok(out) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata =
                mcp_metadata("awareness", &out.stderr, &json!({ "seeds": seed_csv }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(&attempt);
        Err(ripwire_failure_error("awareness", failure, stderr))
    }

    pub(in crate::code_map) async fn execute_exemplar(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        max_tokens: usize,
        _limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let q = query.trim();
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        let is_kind = matches!(q, "fn" | "method" | "class" | "struct" | "iface" | "var");
        if is_kind {
            args.insert("kind".to_string(), json!(q));
        } else {
            args.insert("task".to_string(), json!(q));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "exemplar",
            "exemplar",
            &Value::Object(args),
        )
        .await?;
        if let McpAttempt::Ok(out) = &attempt
            && !out.text.trim().is_empty()
        {
            let compacted = compact_ripwire_cli_output(&out.text);
            let budgeted = truncate_budget(&compacted, max_tokens.saturating_mul(4));
            let mut metadata = mcp_metadata("exemplar", &out.stderr, &json!({ "query": q }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(ToolResult::text(budgeted).with_metadata(metadata));
        }
        let (failure, stderr) = attempt_failure_info(&attempt);
        Err(ripwire_failure_error("exemplar", failure, stderr))
    }
}
