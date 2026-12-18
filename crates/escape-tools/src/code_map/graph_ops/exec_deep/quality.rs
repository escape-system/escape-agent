use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};

use super::super::super::CodeMapTool;
use super::super::super::native_index::{native_quality, tree_root_for};
use super::super::super::precision::{PrecisionMode, scip_for_mode};
use super::super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, find_ripwire_binary, run_ripwire_args,
    trimmed_stderr,
};
use super::super::exec_batch::truncate_budget;
use super::super::mcp::{
    McpAttempt, add_fallback_metadata, mcp_metadata, record_scip_meta, run_mcp_mode, timeout_error,
};
use crate::{ToolContext, ToolError, ToolResult};

fn format_quality_json_or_text(raw: &str, max_chars: usize) -> String {
    let compacted = compact_ripwire_cli_output(raw);
    if compacted.len() <= max_chars {
        return compacted;
    }
    if let Ok(mut val) = serde_json::from_str::<Value>(&compacted)
        && let Some(obj) = val.as_object_mut()
    {
        for arr_key in ["r", "regressions", "findings", "sites", "items"] {
            if let Some(Value::Array(arr)) = obj.get_mut(arr_key)
                && arr.len() > 25
            {
                let orig_len = arr.len();
                arr.truncate(25);
                obj.insert(format!("{arr_key}_truncated_from"), json!(orig_len));
            }
        }
        if let Ok(pretty) = serde_json::to_string_pretty(&val)
            && pretty.len() <= max_chars.max(400)
        {
            return pretty;
        }
    }
    truncate_budget(&compacted, max_chars)
}

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_quality(
        ctx: &ToolContext,
        target_path: &Path,
        mode_query: Option<&str>,
        max_tokens: usize,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let mode = mode_query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("delta");
        let (mcp_tool, flag) = match mode {
            "delta" => (Some("quality_delta"), None),
            "baseline" => (Some("quality_baseline"), None),
            "dead_code" => (None, Some("--dead-code")),
            "clones" => (None, Some("--clones")),
            "hotspots" => (None, Some("--hotspots")),
            "deps" => (None, Some("--deps")),
            "seams" => (None, Some("--seams")),
            other => {
                return Err(ToolError::new(format!(
                    "Invalid quality lens '{other}'. Expected 'delta', 'baseline', 'dead_code', \
                     'clones', 'hotspots', 'deps', or 'seams'."
                )));
            }
        };

        let root = tree_root_for(ctx, target_path);
        let binary = find_ripwire_binary();
        let (hit, failure, stderr_note) = if let Some(cli_flag) = flag {
            try_quality_cli(
                ctx,
                binary.as_deref(),
                &root,
                cli_flag,
                mode,
                max_tokens,
                precision,
            )
            .await?
        } else {
            let verb = mcp_tool.unwrap_or("quality_delta");
            try_quality_mcp(ctx, &root, verb, mode, max_tokens, precision).await?
        };
        if let Some(res) = hit {
            return Ok(res);
        }

        let (mut out, findings) = native_quality(ctx, target_path, mode, limit)?;
        let mut metadata = json!({
            "operation": "quality",
            "mode": mode,
            "engine": "native",
            "findings": findings,
        });
        record_scip_meta(&mut metadata, precision, false);
        add_fallback_metadata(
            &mut out,
            &mut metadata,
            binary.is_none(),
            failure,
            stderr_note,
        );
        Ok(ToolResult::text(out).with_metadata(metadata))
    }
}

async fn try_quality_cli(
    ctx: &ToolContext,
    binary: Option<&Path>,
    root: &Path,
    cli_flag: &str,
    mode: &str,
    max_tokens: usize,
    precision: PrecisionMode,
) -> Result<(Option<ToolResult>, Option<String>, Option<String>), ToolError> {
    let Some(bin) = binary else {
        return Ok((None, None, None));
    };
    let mut args = vec![OsString::from(root.as_os_str()), OsString::from(cli_flag)];
    let scip = scip_for_mode(root, precision);
    if let Some(scip_path) = scip.as_ref() {
        args.push(OsString::from(format!(
            "--scip={}",
            scip_path.to_string_lossy()
        )));
    }
    let cancel = ctx.cancel.clone().unwrap_or_default();
    let cli_res = tokio::select! {
        () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
        res = run_ripwire_args(bin, &args) => res,
    };
    match cli_res {
        Ok(run) => {
            let stderr_note = trimmed_stderr(&run.stderr);
            let trimmed = run.stdout.trim();
            if !trimmed.is_empty() {
                let compacted = compact_ripwire_cli_output(trimmed);
                let budgeted = truncate_budget(&compacted, max_tokens.saturating_mul(4));
                let mut metadata = json!({
                    "operation": "quality",
                    "mode": mode,
                    "engine": "ripwire",
                    "transport": "cli",
                    "token_budget": max_tokens,
                });
                record_scip_meta(&mut metadata, precision, scip.is_some());
                if let Some(err) = stderr_note {
                    metadata["ripwire_stderr"] = json!(err);
                }
                return Ok((
                    Some(ToolResult::text(budgeted).with_metadata(metadata)),
                    None,
                    None,
                ));
            }
            Ok((
                None,
                Some(format!("ripwire {cli_flag} returned empty output")),
                stderr_note,
            ))
        }
        Err(RipwireFailure::Timeout { timeout }) => Err(timeout_error("quality", timeout)),
        Err(RipwireFailure::Spawn { message }) => Ok((None, Some(message), None)),
        Err(RipwireFailure::Exit { code, stderr }) => Ok((
            None,
            Some(format!(
                "ripwire exited with status {}",
                code.map_or_else(|| "signal".to_string(), |c| c.to_string())
            )),
            trimmed_stderr(&stderr),
        )),
    }
}

async fn try_quality_mcp(
    ctx: &ToolContext,
    root: &Path,
    mcp_tool: &str,
    mode: &str,
    max_tokens: usize,
    precision: PrecisionMode,
) -> Result<(Option<ToolResult>, Option<String>, Option<String>), ToolError> {
    let (attempt, used_scip) = run_mcp_mode(
        ctx,
        root,
        precision,
        "quality",
        mcp_tool,
        &json!({ "path": root }),
    )
    .await?;
    match attempt {
        Some(McpAttempt::Ok(out)) if !out.text.trim().is_empty() => {
            let budgeted = format_quality_json_or_text(&out.text, max_tokens.saturating_mul(4));
            let mut metadata = mcp_metadata("quality", &out.stderr, &json!({ "mode": mode }));
            record_scip_meta(&mut metadata, precision, used_scip);
            Ok((
                Some(ToolResult::text(budgeted).with_metadata(metadata)),
                None,
                None,
            ))
        }
        Some(McpAttempt::Ok(out)) => Ok((
            None,
            Some(format!("ripwire {mcp_tool} returned empty output")),
            trimmed_stderr(&out.stderr),
        )),
        Some(McpAttempt::Fallback { error, stderr }) => {
            Ok((None, Some(error), trimmed_stderr(&stderr)))
        }
        Some(McpAttempt::CliOnly { stderr }) => Ok((
            None,
            Some(format!("ripwire binary does not support MCP {mcp_tool}")),
            trimmed_stderr(&stderr),
        )),
        None => Ok((None, None, None)),
    }
}
