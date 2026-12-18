use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};

use super::super::super::super::CodeMapTool;
use super::super::super::super::files::TempScratchFile;
use super::super::super::super::native_index::tree_root_for;
use super::super::super::super::precision::PrecisionMode;
use super::super::super::super::radar::partition_task_with_precision;
use super::super::super::super::ripwire::find_ripwire_binary;
use super::super::super::mcp::add_fallback_metadata;
use super::super::try_cli_op;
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
        let root = tree_root_for(ctx, target_path);
        let q = query.map(str::trim).unwrap_or_default();
        let mut cli_failure: Option<String> = None;
        let mut cli_stderr: Option<String> = None;
        if let Some(binary) = find_ripwire_binary() {
            let (args, meta, _brief_guard) =
                plan_lanes_cli_args(&root, q, partitions, brief_lines)?;
            match try_cli_op(
                ctx,
                &root,
                &binary,
                "plan_lanes",
                args,
                max_tokens,
                precision,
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
        let n = partitions
            .or_else(|| brief_lines.map(<[String]>::len))
            .unwrap_or(2)
            .clamp(2, 16);
        let part =
            partition_task_with_precision(ctx, target_path, q, n, max_tokens, precision).await?;
        let mut text = part.format_for_tool();
        let mut metadata = json!({
            "operation": "plan_lanes",
            "engine": "native",
            "lanes": n,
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
