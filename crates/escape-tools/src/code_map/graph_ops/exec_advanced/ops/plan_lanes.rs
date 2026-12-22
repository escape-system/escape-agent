use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};

use super::super::super::super::CodeMapTool;
use super::super::super::super::files::{TempScratchFile, tree_root_for};
use super::super::super::super::precision::PrecisionMode;
use super::super::super::mcp::require_ripwire_binary;
use super::super::run_cli_op;
use crate::{ToolContext, ToolError, ToolResult};

fn plan_lanes_cli_args(
    root: &Path,
    q: &str,
    partitions: Option<usize>,
    brief_lines: Option<&[String]>,
) -> Result<(Vec<OsString>, Value, Option<TempScratchFile>), ToolError> {
    if let Some(refs) = q.strip_prefix("merge:") {
        return Ok((
            vec![
                OsString::from(root.as_os_str()),
                OsString::from(format!("--merge-scout={}", refs.trim())),
            ],
            json!({
                "operation": "plan_lanes",
                "mode": "merge_scout",
                "engine": "ripwire",
                "transport": "cli",
            }),
            None,
        ));
    }
    if let Some(lines) = brief_lines.filter(|l| !l.is_empty()) {
        let payload = format!("{}\n", lines.join("\n"));
        let tmp = TempScratchFile::write_new("oc-brief", ".txt", payload.as_bytes())?;
        let arg = OsString::from(format!("--brief={}", tmp.path().display()));
        return Ok((
            vec![
                OsString::from(root.as_os_str()),
                OsString::from("--plan-lanes"),
                arg,
            ],
            json!({
                "operation": "plan_lanes",
                "mode": "brief",
                "lanes": lines.len(),
                "engine": "ripwire",
                "transport": "cli",
            }),
            Some(tmp),
        ));
    }
    let n = partitions.unwrap_or(2);
    let task = if q.is_empty() {
        "Split workspace changes across lanes"
    } else {
        q
    };
    Ok((
        vec![
            OsString::from(root.as_os_str()),
            OsString::from(format!("--plan-lanes={n}")),
            OsString::from(format!("--task={task}")),
        ],
        json!({
            "operation": "plan_lanes",
            "mode": "task",
            "lanes": n,
            "engine": "ripwire",
            "transport": "cli",
        }),
        None,
    ))
}

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_plan_lanes(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        partitions: Option<usize>,
        brief_lines: Option<&[String]>,
        max_tokens: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "plan_lanes").await?;
        let root = tree_root_for(ctx, target_path);
        let q = query.map(str::trim).unwrap_or_default();
        let (args, meta, _brief_guard) = plan_lanes_cli_args(&root, q, partitions, brief_lines)?;
        run_cli_op(
            ctx,
            &root,
            &binary,
            "plan_lanes",
            args,
            max_tokens,
            precision,
            meta,
        )
        .await
    }
}
