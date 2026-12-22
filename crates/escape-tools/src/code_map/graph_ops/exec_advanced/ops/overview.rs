use std::ffi::OsString;
use std::path::Path;

use serde_json::json;

use super::super::super::super::CodeMapTool;
use super::super::super::super::files::tree_root_for;
use super::super::super::super::precision::PrecisionMode;
use super::super::super::mcp::require_ripwire_binary;
use super::super::run_cli_op;
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_overview(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        max_tokens: usize,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "overview").await?;
        let root = tree_root_for(ctx, target_path);
        let mode = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("report");
        let mut args = vec![OsString::from(root.as_os_str())];
        match mode {
            "tree" => args.push(OsString::from("--tree")),
            "external" | "external_surface" => {
                args.push(OsString::from("--external-surface"));
                args.push(OsString::from(format!("--limit={limit}")));
            }
            "mermaid" => args.push(OsString::from("--mermaid")),
            "lint" => {
                args.push(OsString::from("--lint"));
                args.push(OsString::from(format!("--limit={limit}")));
            }
            "doctor" => args.push(OsString::from("--doctor")),
            "notes" => args.push(OsString::from("--notes")),
            "skipped" => args.push(OsString::from("--skipped")),
            _ => args.push(OsString::from("--report")),
        }
        let meta = json!({
            "operation": "overview",
            "mode": mode,
            "engine": "ripwire",
            "transport": "cli",
        });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "overview",
            args,
            max_tokens,
            PrecisionMode::Fast,
            meta,
        )
        .await
    }
}
