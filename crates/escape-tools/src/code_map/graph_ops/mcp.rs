//! `ripwire --mcp` transport: auto-install gate, attempt classification,
//! precision finalization, metadata/result builders and scope matching shared
//! by every graph operation.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::super::precision::{PrecisionMode, append_lsp_precision, scip_for_mode};
use super::super::ripwire::{configured_ripwire_timeout, ensure_ripwire_installed, trimmed_stderr};
use super::super::ripwire_mcp::{McpCallError, McpToolOutput, call_mcp_tool_with_scip};

use crate::{ToolContext, ToolError, ToolResult};

/// Outcome of attempting an operation against the persistent `ripwire --mcp` pool.
pub(in crate::code_map) enum McpAttempt {
    Ok(McpToolOutput),
    CliOnly { stderr: Vec<u8> },
    Fallback { error: String, stderr: Vec<u8> },
}

pub(in crate::code_map) async fn require_ripwire_binary(
    ctx: &ToolContext,
    operation: &str,
) -> Result<PathBuf, ToolError> {
    if ctx
        .cancel
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
    {
        return Err(ToolError::new("Tool execution cancelled"));
    }
    ensure_ripwire_installed(ctx.cancel.as_ref())
        .await
        .map_err(|err| err.to_tool_error(operation))
}

pub(in crate::code_map) fn timeout_error(operation: &str, timeout: Duration) -> ToolError {
    ToolError::new(format!(
        "ripwire did not finish within {} ms; raise ESCAPE_RIPWIRE_TIMEOUT_MS \
         or pass `query` to narrow the scan",
        timeout.as_millis()
    ))
    .with_metadata(json!({
        "operation": operation,
        "engine": "ripwire",
        "timeout_ms": timeout.as_millis(),
    }))
}

pub(in crate::code_map) fn timeout_error_with_phase(
    operation: &str,
    timeout: Duration,
    cold: bool,
) -> ToolError {
    let (phase, env_hint) = if cold {
        (
            "cold start",
            "ESCAPE_RIPWIRE_COLD_TIMEOUT_MS or ESCAPE_RIPWIRE_TIMEOUT_MS",
        )
    } else {
        ("warm daemon", "ESCAPE_RIPWIRE_TIMEOUT_MS")
    };
    ToolError::new(format!(
        "ripwire did not finish within {} ms ({phase}); raise {env_hint} \
         or pass `query` to narrow the scan",
        timeout.as_millis()
    ))
    .with_metadata(json!({
        "operation": operation,
        "engine": "ripwire",
        "timeout_ms": timeout.as_millis(),
        "cold_start": cold,
    }))
}

pub(in crate::code_map) fn ripwire_failure_error(
    operation: &str,
    failure: Option<String>,
    stderr: Option<String>,
) -> ToolError {
    let reason = failure.unwrap_or_else(|| "ripwire returned no usable output".to_owned());
    let msg = match stderr.as_deref() {
        Some(err) if !err.is_empty() && !reason.contains(err) => {
            format!("code_intel({operation}) via ripwire failed: {reason}: {err}")
        }
        _ => format!("code_intel({operation}) via ripwire failed: {reason}"),
    };
    let mut metadata = json!({
        "operation": operation,
        "engine": "ripwire",
        "ripwire_error": reason,
    });
    if let Some(err) = stderr {
        metadata["ripwire_stderr"] = json!(err);
    }
    ToolError::new(msg).with_metadata(metadata)
}

pub(super) async fn run_mcp(
    ctx: &ToolContext,
    root: &Path,
    operation: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpAttempt, ToolError> {
    run_mcp_with_scip(ctx, root, None, operation, tool_name, arguments).await
}

pub(super) async fn run_mcp_with_scip(
    ctx: &ToolContext,
    root: &Path,
    scip_path: Option<&Path>,
    operation: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpAttempt, ToolError> {
    let binary = require_ripwire_binary(ctx, operation).await?;
    let cancel = ctx.cancel.clone().unwrap_or_default();
    let timeout = configured_ripwire_timeout();

    match call_mcp_tool_with_scip(
        &binary, root, scip_path, &cancel, timeout, tool_name, arguments,
    )
    .await
    {
        Ok(out) => Ok(McpAttempt::Ok(out)),
        Err(McpCallError::Timeout { timeout, cold }) => {
            Err(timeout_error_with_phase(operation, timeout, cold))
        }
        Err(McpCallError::Cancelled) => Err(ToolError::new("Tool execution cancelled")),
        Err(McpCallError::CliOnly { stderr }) => Ok(McpAttempt::CliOnly { stderr }),
        Err(McpCallError::Tool { message, stderr } | McpCallError::Io { message, stderr }) => {
            Ok(McpAttempt::Fallback {
                error: message,
                stderr,
            })
        }
    }
}

pub(in crate::code_map) async fn run_mcp_mode(
    ctx: &ToolContext,
    root: &Path,
    precision: PrecisionMode,
    operation: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<(McpAttempt, bool), ToolError> {
    let scip = scip_for_mode(root, precision);
    let used_scip = scip.is_some();
    let attempt =
        run_mcp_with_scip(ctx, root, scip.as_deref(), operation, tool_name, arguments).await?;
    Ok((attempt, used_scip))
}

pub(crate) fn parse_mcp_json_text(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(trimmed).ok().or_else(|| {
        let end = trimmed.rfind('}')?;
        serde_json::from_str::<Value>(&trimmed[..=end]).ok()
    })
}

pub(super) fn record_scip_meta(metadata: &mut Value, precision: PrecisionMode, used_scip: bool) {
    if precision != PrecisionMode::Fast {
        metadata["precision"] = json!(precision.as_str());
    }
    if used_scip {
        metadata["scip_overlay"] = json!(true);
    }
}

pub(super) fn matches_scope(rel_file: &str, rel_scope: Option<&str>) -> bool {
    let Some(prefix) = rel_scope else {
        return true;
    };
    let norm = rel_file.replace('\\', "/");
    norm == prefix || norm.starts_with(&format!("{prefix}/"))
}

pub(super) fn mcp_metadata(operation: &str, stderr: &[u8], extra: &Value) -> Value {
    let mut metadata = json!({
        "operation": operation,
        "engine": "ripwire",
        "transport": "mcp",
    });
    if let (Some(dst), Some(src)) = (metadata.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    if let Some(s) = trimmed_stderr(stderr) {
        metadata["ripwire_stderr"] = json!(s);
    }
    metadata
}

pub(super) fn build_mcp_result(
    operation: &str,
    text: String,
    stderr: &[u8],
    extra: &Value,
) -> ToolResult {
    ToolResult::text(text).with_metadata(mcp_metadata(operation, stderr, extra))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finalize_precision(
    ctx: &ToolContext,
    target_path: &Path,
    op: &str,
    query: &str,
    precision: PrecisionMode,
    used_scip: bool,
    mut out: String,
    mut metadata: Value,
) -> ToolResult {
    record_scip_meta(&mut metadata, precision, used_scip);
    if !query.is_empty() {
        append_lsp_precision(
            ctx,
            target_path,
            op,
            query,
            precision,
            &mut out,
            &mut metadata,
        )
        .await;
    }
    ToolResult::text(out).with_metadata(metadata)
}
