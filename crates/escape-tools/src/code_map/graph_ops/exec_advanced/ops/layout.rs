use std::ffi::OsString;
use std::path::Path;

use serde_json::json;

use super::super::super::super::CodeMapTool;
use super::super::super::super::native_index::tree_root_for;
use super::super::super::super::precision::PrecisionMode;
use super::super::super::super::ripwire::find_ripwire_binary;
use super::super::run_cli_op;
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_layout(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let Some(binary) = find_ripwire_binary() else {
            return Err(ToolError::new(
                "Operation 'layout' requires `ripwire` binary on PATH.",
            ));
        };
        let q = query.trim();
        let flag = if q.eq_ignore_ascii_case("affinity") {
            "--field-affinity".to_owned()
        } else if let Some(sym) = q.strip_prefix("affinity:") {
            let s = sym.trim();
            if s.is_empty() {
                "--field-affinity".to_owned()
            } else {
                format!("--field-affinity={s}")
            }
        } else {
            format!("--layout={q}")
        };
        let args = vec![OsString::from(root.as_os_str()), OsString::from(flag)];
        let meta = json!({
            "operation": "layout",
            "engine": "ripwire",
            "transport": "cli",
            "query": q,
        });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "layout",
            args,
            2400,
            PrecisionMode::Fast,
            meta,
        )
        .await
    }
}
