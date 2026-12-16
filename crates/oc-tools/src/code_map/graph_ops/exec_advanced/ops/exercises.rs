use std::ffi::OsString;
use std::path::Path;

use serde_json::json;

use super::super::super::super::CodeMapTool;
use super::super::super::super::native_index::tree_root_for;
use super::super::super::super::precision::PrecisionMode;
use super::super::super::super::ripwire::find_ripwire_binary;
use super::super::super::mcp::add_fallback_metadata;
use super::super::try_cli_op;
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_exercises(
        ctx: &ToolContext,
        target_path: &Path,
        test_file: &str,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mut cli_failure: Option<String> = None;
        let mut cli_stderr: Option<String> = None;
        if let Some(binary) = find_ripwire_binary() {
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
            match try_cli_op(
                ctx,
                &root,
                &binary,
                "exercises",
                args,
                2000,
                PrecisionMode::Fast,
                meta,
            )
            .await?
            {
                Ok(res) => return Ok(res),
                Err((f, e)) => {
                    cli_failure = Some(f);
                    cli_stderr = e;
                }
            }
        }
        let abs = Path::new(test_file);
        let target = if abs.is_absolute() {
            abs.to_path_buf()
        } else {
            root.join(test_file)
        };
        let ctx_owned = ctx.clone();
        let mut res = tokio::task::spawn_blocking(move || {
            CodeMapTool::execute_outline(&ctx_owned, &target, limit)
        })
        .await
        .map_err(|e| ToolError::new(format!("Exercises task failed: {e}")))??;
        let mut text = res.output.take().unwrap_or_default();
        let mut meta = res.metadata.take().unwrap_or_else(|| json!({}));
        add_fallback_metadata(
            &mut text,
            &mut meta,
            find_ripwire_binary().is_none(),
            cli_failure,
            cli_stderr,
        );
        res.output = Some(text);
        res.metadata = Some(meta);
        Ok(res)
    }
}
