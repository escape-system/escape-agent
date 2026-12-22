use std::path::Path;

use serde_json::{Map, Value, json};

use super::super::super::CodeMapTool;
use super::super::super::files::tree_root_for;
use super::super::super::precision::PrecisionMode;
use super::super::super::ripwire::compact_ripwire_cli_output;
use super::super::exec_query::attempt_failure_info;
use super::super::mcp::{
    McpAttempt, finalize_precision, mcp_metadata, record_scip_meta, ripwire_failure_error,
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
        if let McpAttempt::Ok(out) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("owners", &out.stderr, &json!({}));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(&attempt);
        Err(ripwire_failure_error("owners", failure, stderr))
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
        if let McpAttempt::Ok(out) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("mentions", &out.stderr, &json!({ "query": query }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(&attempt);
        Err(ripwire_failure_error("mentions", failure, stderr))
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
        if let McpAttempt::Ok(out) = &attempt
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
        let (failure, stderr) = attempt_failure_info(&attempt);
        Err(ripwire_failure_error("whereis", failure, stderr))
    }
}
