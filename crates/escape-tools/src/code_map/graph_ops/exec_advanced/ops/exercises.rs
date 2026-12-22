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
    pub(in crate::code_map) async fn execute_exercises(
        ctx: &ToolContext,
        target_path: &Path,
        test_file: &str,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "exercises").await?;
        let root = tree_root_for(ctx, target_path);
        let args = vec![
            OsString::from(root.as_os_str()),
            OsString::from(format!("--exercises={test_file}")),
            OsString::from(format!("--limit={limit}")),
        ];
        let meta = json!({
            "operation": "exercises",
            "engine": "ripwire",
            "transport": "cli",
            "test_file": test_file,
        });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "exercises",
            args,
            2000,
            PrecisionMode::Fast,
            meta,
        )
        .await
    }
}
