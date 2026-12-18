//! Advanced `ripwire` 0.6.8 operations: `recall`, `pattern`, `safe_delete`,
//! `pr_context`, `plan_lanes`, `exercises`, `layout`, and `overview`.

mod advisor;
mod ops;

pub(in crate::code_map) use advisor::attach_ai_advice;

use std::ffi::OsString;
use std::path::Path;

use serde_json::{Value, json};

use super::super::CodeMapTool;
use super::super::native_index::{native_affected, relative_scope, tree_root_for};
use super::super::precision::{PrecisionMode, scip_for_mode};
use super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, find_ripwire_binary, run_ripwire_args,
    trimmed_stderr,
};
use super::exec_batch::{detect_git_changed_csv, truncate_budget};
use super::exec_query::attempt_failure_info;
use super::mcp::{
    McpAttempt, add_fallback_metadata, mcp_metadata, record_scip_meta, run_mcp, timeout_error,
};
use crate::{ToolContext, ToolError, ToolResult};
use ops::{native_markdown_recall, native_pattern_search};

#[allow(clippy::too_many_arguments)]
pub(super) async fn try_cli_op(
    ctx: &ToolContext,
    root: &Path,
    binary: &Path,
    op: &str,
    args: Vec<OsString>,
    max_tokens: usize,
    precision: PrecisionMode,
    mut metadata: Value,
) -> Result<Result<ToolResult, (String, Option<String>)>, ToolError> {
    let scip = scip_for_mode(root, precision);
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
            Ok(Ok(ToolResult::text(out).with_metadata(metadata)))
        }
        Err(RipwireFailure::Timeout { timeout }) => Err(timeout_error(op, timeout)),
        Err(RipwireFailure::Spawn { message }) => Ok(Err((message, None))),
        Err(RipwireFailure::Exit { code, stderr }) => Ok(Err((
            format!(
                "ripwire {op} failed ({})",
                code.map_or_else(|| "signal".to_string(), |c| c.to_string())
            ),
            trimmed_stderr(&stderr),
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_cli_op(
    ctx: &ToolContext,
    root: &Path,
    binary: &Path,
    op: &str,
    args: Vec<OsString>,
    max_tokens: usize,
    precision: PrecisionMode,
    metadata: Value,
) -> Result<ToolResult, ToolError> {
    match try_cli_op(ctx, root, binary, op, args, max_tokens, precision, metadata).await? {
        Ok(res) => Ok(res),
        Err((msg, stderr)) => Err(ToolError::new(match stderr {
            Some(err) => format!("{msg}: {err}"),
            None => msg,
        })),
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
        let root = tree_root_for(ctx, target_path);
        let attempt = run_mcp(
            ctx,
            &root,
            "recall",
            "memory_recall",
            &json!({ "path": root, "task": query, "budget_tokens": max_tokens, "top_k": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let text = compact_ripwire_cli_output(&out.text);
            let meta = mcp_metadata("recall", &out.stderr, &json!({ "query": query }));
            return Ok(ToolResult::text(text).with_metadata(meta));
        }

        let (mut failure, mut stderr) = attempt_failure_info(attempt.as_ref());
        if let Some(binary) = find_ripwire_binary() {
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
            match try_cli_op(
                ctx,
                &root,
                &binary,
                "recall",
                args,
                max_tokens,
                PrecisionMode::Fast,
                meta,
            )
            .await?
            {
                Ok(res) => return Ok(res),
                Err((f, e)) => {
                    failure = Some(f);
                    stderr = e.or(stderr);
                }
            }
        }

        let ctx_owned = ctx.clone();
        let target_owned = target_path.to_path_buf();
        let query_owned = query.to_owned();
        let (mut text, hits) = tokio::task::spawn_blocking(move || {
            native_markdown_recall(&ctx_owned, &target_owned, &query_owned, max_tokens, limit)
        })
        .await
        .map_err(|e| ToolError::new(format!("Recall task failed: {e}")))??;
        let mut metadata = json!({ "operation": "recall", "engine": "native", "hits": hits });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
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
        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);
        let trimmed = query.trim();

        let mut cli_failure: Option<String> = None;
        let mut cli_stderr: Option<String> = None;
        if let Some(binary) = find_ripwire_binary() {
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
            match try_cli_op(
                ctx,
                &root,
                &binary,
                "pattern",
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

        let needle = trimmed
            .strip_prefix("regex:")
            .or_else(|| trimmed.strip_prefix("grep:"))
            .or_else(|| trimmed.strip_prefix("match:"))
            .unwrap_or(trimmed)
            .trim()
            .to_owned();
        let is_regex = trimmed.starts_with("regex:");
        let is_sexp = trimmed.starts_with("match:");
        let ctx_owned = ctx.clone();
        let target_owned = target_path.to_path_buf();
        let and_owned = and_lit.map(str::to_owned);
        let not_owned = not_lit.map(str::to_owned);
        let grep_in_owned = grep_in.map(str::to_owned);
        let (mut text, hits) = tokio::task::spawn_blocking(move || {
            native_pattern_search(
                &ctx_owned,
                &target_owned,
                &needle,
                and_owned.as_deref(),
                not_owned.as_deref(),
                grep_in_owned.as_deref(),
                context_lines.unwrap_or(0),
                is_regex,
                is_sexp,
                limit,
            )
        })
        .await
        .map_err(|e| ToolError::new(format!("Pattern search task failed: {e}")))??;
        let mut metadata = json!({ "operation": "pattern", "engine": "native", "hits": hits });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            cli_failure,
            cli_stderr,
        );
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_safe_delete(
        ctx: &ToolContext,
        target_path: &Path,
        symbol: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mut cli_failure: Option<String> = None;
        let mut cli_stderr: Option<String> = None;
        if let Some(binary) = find_ripwire_binary() {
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
            match try_cli_op(
                ctx,
                &root,
                &binary,
                "safe_delete",
                args,
                2400,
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
        let refs =
            CodeMapTool::execute_references(ctx, target_path, symbol, limit, precision).await?;
        let impact =
            CodeMapTool::execute_impact(ctx, target_path, symbol, limit, precision).await?;
        let mut text = format!(
            "Safe-delete check for `{symbol}` (native fallback):\n{}\n\n{}",
            refs.output.unwrap_or_default(),
            impact.output.unwrap_or_default()
        );
        let mut metadata = json!({
            "operation": "safe_delete",
            "engine": "native",
            "symbol": symbol,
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

    pub(in crate::code_map) async fn execute_pr_context(
        ctx: &ToolContext,
        target_path: &Path,
        base_ref: Option<&str>,
        max_tokens: usize,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mut cli_failure: Option<String> = None;
        let mut cli_stderr: Option<String> = None;
        if let Some(binary) = find_ripwire_binary() {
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
            let meta =
                json!({ "operation": "pr_context", "engine": "ripwire", "transport": "cli" });
            match try_cli_op(
                ctx,
                &root,
                &binary,
                "pr_context",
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
        let csv = detect_git_changed_csv(&root).await;
        let (raw_text, count) = if csv.trim().is_empty() {
            ("No git working-tree changes found.".to_owned(), 0)
        } else {
            let ctx_owned = ctx.clone();
            let target_owned = target_path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                native_affected(&ctx_owned, &target_owned, &csv, limit)
            })
            .await
            .map_err(|e| ToolError::new(format!("PR context task failed: {e}")))??
        };
        let mut text = format!("PR context (native fallback):\n{raw_text}");
        let mut metadata = json!({
            "operation": "pr_context",
            "engine": "native",
            "affected_tests": count,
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
