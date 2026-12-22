//! Advanced `ripwire` operations: `recall`, `pattern`, `safe_delete`,
//! `pr_context`, `plan_lanes`, `exercises`, `layout`, and `overview`.

mod advisor;
mod ops;

pub(in crate::code_map) use advisor::attach_ai_advice;

use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};

use super::super::CodeMapTool;
use super::super::files::{relative_scope, tree_root_for};
use super::super::precision::PrecisionMode;
use super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, run_ripwire_args, trimmed_stderr,
};
use super::exec_batch::truncate_budget;
use super::mcp::{
    McpAttempt, mcp_metadata, record_scip_meta, require_ripwire_binary, ripwire_failure_error,
    run_mcp, timeout_error,
};
use crate::{ToolContext, ToolError, ToolResult};

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_cli_op(
    ctx: &ToolContext,
    root: &Path,
    binary: &Path,
    op: &str,
    args: Vec<OsString>,
    max_tokens: usize,
    precision: PrecisionMode,
    mut metadata: Value,
) -> Result<ToolResult, ToolError> {
    let scip = super::super::precision::scip_for_mode(root, precision);
    let mut full_args = args;
    if let Some(scip_path) = scip.as_ref() {
        full_args.push(OsString::from(format!("--scip={}", scip_path.display())));
    }
    let cancel = ctx.cancel.clone().unwrap_or_default();
    let res = tokio::select! {
        () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
        out = run_ripwire_args(binary, &full_args) => out,
    };
    match res {
        Ok(run) => {
            let compacted = compact_ripwire_cli_output(&run.stdout);
            let out = truncate_budget(&compacted, max_tokens.saturating_mul(4).max(400));
            record_scip_meta(&mut metadata, precision, scip.is_some());
            if let Some(err) = trimmed_stderr(&run.stderr) {
                metadata["ripwire_stderr"] = json!(err);
            }
            Ok(ToolResult::text(out).with_metadata(metadata))
        }
        Err(RipwireFailure::Timeout { timeout }) => Err(timeout_error(op, timeout)),
        Err(RipwireFailure::Spawn { message }) => {
            Err(ripwire_failure_error(op, Some(message), None))
        }
        Err(RipwireFailure::Exit { code, stderr }) => Err(ripwire_failure_error(
            op,
            Some(format!(
                "ripwire {op} failed ({})",
                code.map_or_else(|| "signal".to_string(), |c| c.to_string())
            )),
            trimmed_stderr(&stderr),
        )),
    }
}

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_recall(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        max_tokens: usize,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "recall").await?;
        let root = tree_root_for(ctx, target_path);
        let attempt = run_mcp(
            ctx,
            &root,
            "recall",
            "memory_recall",
            &json!({ "path": root, "task": query, "budget_tokens": max_tokens, "top_k": limit }),
        )
        .await?;
        if let McpAttempt::Ok(out) = &attempt
            && !out.text.trim().is_empty()
        {
            let text = compact_ripwire_cli_output(&out.text);
            let meta = mcp_metadata("recall", &out.stderr, &json!({ "query": query }));
            return Ok(ToolResult::text(text).with_metadata(meta));
        }

        let args = vec![
            OsString::from(root.as_os_str()),
            OsString::from(format!("--recall={query}")),
            OsString::from(format!("--max-tokens={max_tokens}")),
        ];
        let meta = json!({
            "operation": "recall",
            "engine": "ripwire",
            "transport": "cli",
            "query": query,
        });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "recall",
            args,
            max_tokens,
            PrecisionMode::Fast,
            meta,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::code_map) async fn execute_pattern(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        and_lit: Option<&str>,
        not_lit: Option<&str>,
        grep_in: Option<&str>,
        context_lines: Option<usize>,
        limit: usize,
        max_tokens: usize,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "pattern").await?;
        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);
        let trimmed = query.trim();

        // `ripwire` only accepts `--in=DIR` alongside `--rank-by=churn-decay`;
        // pattern/grep/regex/match scope directly via the positional target path.
        let scope_target = if rel_scope.is_some() {
            target_path
        } else {
            root.as_path()
        };
        let mut args = vec![OsString::from(scope_target.as_os_str())];
        let mode = if let Some(sexp) = trimmed.strip_prefix("match:") {
            args.push(OsString::from(format!("--match={}", sexp.trim())));
            "match"
        } else if let Some(pat) = trimmed.strip_prefix("regex:") {
            args.push(OsString::from(format!("--regex={}", pat.trim())));
            args.push(OsString::from("--handles"));
            "regex"
        } else if let Some(lit) = trimmed.strip_prefix("grep:") {
            args.push(OsString::from(format!("--grep={}", lit.trim())));
            args.push(OsString::from("--handles"));
            "grep"
        } else if and_lit.is_some() || not_lit.is_some() {
            args.push(OsString::from(format!("--grep={trimmed}")));
            args.push(OsString::from("--handles"));
            "grep"
        } else {
            args.push(OsString::from(format!("--pattern={trimmed}")));
            args.push(OsString::from("--handles"));
            "pattern"
        };
        if let Some(and_v) = and_lit.filter(|s| !s.is_empty()) {
            args.push(OsString::from(format!("--and={and_v}")));
        }
        if let Some(not_v) = not_lit.filter(|s| !s.is_empty()) {
            args.push(OsString::from(format!("--not={not_v}")));
        }
        if let Some(span) = grep_in.filter(|_| mode != "pattern") {
            args.push(OsString::from(format!("--grep-in={span}")));
        }
        if let Some(c) = context_lines.filter(|_| mode != "pattern") {
            args.push(OsString::from(format!("--grep-context={c}")));
        }
        args.push(OsString::from(format!("--limit={limit}")));

        let meta = json!({
            "operation": "pattern",
            "mode": mode,
            "engine": "ripwire",
            "transport": "cli",
            "query": trimmed,
        });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "pattern",
            args,
            max_tokens,
            PrecisionMode::Fast,
            meta,
        )
        .await
    }

    pub(in crate::code_map) async fn execute_safe_delete(
        ctx: &ToolContext,
        target_path: &Path,
        symbol: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "safe_delete").await?;
        let root = tree_root_for(ctx, target_path);
        let args = vec![
            OsString::from(root.as_os_str()),
            OsString::from(format!("--safe-delete={symbol}")),
            OsString::from(format!("--limit={limit}")),
        ];
        let meta = json!({
            "operation": "safe_delete",
            "engine": "ripwire",
            "transport": "cli",
            "symbol": symbol,
        });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "safe_delete",
            args,
            2400,
            precision,
            meta,
        )
        .await
    }

    pub(in crate::code_map) async fn execute_pr_context(
        ctx: &ToolContext,
        target_path: &Path,
        base_ref: Option<&str>,
        max_tokens: usize,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "pr_context").await?;
        let root = tree_root_for(ctx, target_path);
        let flag = match base_ref.map(str::trim).filter(|s| !s.is_empty()) {
            Some(r) => format!("--pr-context={r}"),
            None => "--pr-context".to_owned(),
        };
        let args = vec![
            OsString::from(root.as_os_str()),
            OsString::from(flag),
            OsString::from(format!("--token-budget={max_tokens}")),
            OsString::from(format!("--limit={limit}")),
        ];
        let meta = json!({ "operation": "pr_context", "engine": "ripwire", "transport": "cli" });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "pr_context",
            args,
            max_tokens,
            precision,
            meta,
        )
        .await
    }
}
