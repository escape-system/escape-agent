use std::ffi::OsString;
use std::path::Path;

use serde_json::json;

use super::super::super::super::CodeMapTool;
use super::super::super::super::native_index::{native_map, native_outline, tree_root_for};
use super::super::super::super::precision::PrecisionMode;
use super::super::super::super::ripwire::find_ripwire_binary;
use super::super::super::mcp::add_fallback_metadata;
use super::super::try_cli_op;
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_overview(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        max_tokens: usize,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mode = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("report");
        let mut cli_failure: Option<String> = None;
        let mut cli_stderr: Option<String> = None;
        if let Some(binary) = find_ripwire_binary() {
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
            match try_cli_op(
                ctx,
                &root,
                &binary,
                "overview",
                args,
                max_tokens,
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
        let ctx_owned = ctx.clone();
        let target_owned = target_path.to_path_buf();
        let mode_owned = mode.to_owned();
        let mut text = tokio::task::spawn_blocking(move || match mode_owned.as_str() {
            "tree" => native_outline(&ctx_owned, &target_owned, limit).map(|(t, _, _)| t),
            _ => native_map(&ctx_owned, &target_owned, "", None, max_tokens, limit)
                .map(|(t, _, _)| t),
        })
        .await
        .map_err(|e| ToolError::new(format!("Overview task failed: {e}")))??;
        let mut metadata = json!({
            "operation": "overview",
            "mode": mode,
            "engine": "native",
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            cli_failure,
            cli_stderr,
        );
        Ok(ToolResult::text(text).with_metadata(metadata))
    }
}
