use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::super::super::CodeMapTool;
use super::super::super::files::{collect_code_files, read_bounded_file, relative_to};
use super::super::super::native_index::{native_affected, tree_root_for};
use super::super::super::precision::{PrecisionMode, scip_for_mode};
use super::super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, find_ripwire_binary,
    run_ripwire_args_with_allowed_exit, trimmed_stderr,
};
use super::super::exec_batch::{detect_git_changed_csv, truncate_budget};
use super::super::exec_query::attempt_failure_info;
use super::super::mcp::{
    McpAttempt, add_fallback_metadata, mcp_metadata, record_scip_meta, run_mcp_mode, timeout_error,
};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_stray(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        args.insert("limit".to_string(), json!(limit));
        if let Some(k) = query.map(str::trim).filter(|s| !s.is_empty()) {
            args.insert("kind".to_string(), json!(k));
        }
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "stray",
            "stray_content",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("stray", &out.stderr, &json!({}));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, count) = native_stray_scan(ctx, &root, query, limit)?;
        let mut metadata = json!({
            "operation": "stray",
            "engine": "native",
            "findings": count,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_verify(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        max_tokens: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let raw_q = query.map_or("", str::trim);
        if let Some(sym) = raw_q.strip_prefix("edit_check:")
            && let Some(hit) = try_verify_edit_check(ctx, &root, sym.trim(), precision).await?
        {
            return Ok(hit);
        }

        let Some(binary) = find_ripwire_binary() else {
            return verify_native_fallback(ctx, target_path, &root, raw_q).await;
        };

        let mut args = vec![OsString::from(root.as_os_str())];
        let mut allowed_codes: &[i32] = &[];
        let mode = if raw_q.is_empty()
            || raw_q.eq_ignore_ascii_case("test_gate")
            || raw_q.eq_ignore_ascii_case("gate")
        {
            args.push(OsString::from("--test-gate"));
            allowed_codes = &[4];
            "test_gate"
        } else if let Some(csv) = raw_q
            .strip_prefix("test_gate:")
            .or_else(|| raw_q.strip_prefix("gate:"))
        {
            let trimmed = csv.trim();
            if trimmed.is_empty() {
                args.push(OsString::from("--test-gate"));
            } else {
                args.push(OsString::from(format!("--test-gate={trimmed}")));
            }
            allowed_codes = &[4];
            "test_gate"
        } else {
            args.push(OsString::from(format!("--verify={raw_q}")));
            "claim"
        };

        let scip = scip_for_mode(&root, precision);
        if let Some(scip_path) = scip.as_ref() {
            args.push(OsString::from(format!("--scip={}", scip_path.display())));
        }

        let cancel = ctx.cancel.clone().unwrap_or_default();
        let cli_res = tokio::select! {
            () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
            res = run_ripwire_args_with_allowed_exit(&binary, &args, allowed_codes) => res,
        };
        match cli_res {
            Ok(run) => {
                let compacted = compact_ripwire_cli_output(&run.stdout);
                let out = truncate_budget(&compacted, max_tokens.saturating_mul(4));
                let mut metadata = json!({
                    "operation": "verify",
                    "mode": mode,
                    "engine": "ripwire",
                    "transport": "cli",
                });
                record_scip_meta(&mut metadata, precision, scip.is_some());
                if let Some(err) = trimmed_stderr(&run.stderr) {
                    metadata["ripwire_stderr"] = json!(err);
                }
                Ok(ToolResult::text(out).with_metadata(metadata))
            }
            Err(RipwireFailure::Timeout { timeout }) => Err(timeout_error("verify", timeout)),
            Err(RipwireFailure::Spawn { message }) => Err(ToolError::new(message)),
            Err(RipwireFailure::Exit { code, stderr }) => Err(ToolError::new(format!(
                "ripwire verify failed ({}): {}",
                code.map_or_else(|| "signal".to_string(), |c| c.to_string()),
                trimmed_stderr(&stderr).unwrap_or_default()
            ))),
        }
    }
}

async fn try_verify_edit_check(
    ctx: &ToolContext,
    root: &Path,
    symbol: &str,
    precision: PrecisionMode,
) -> Result<Option<ToolResult>, ToolError> {
    let (attempt, used_scip) = run_mcp_mode(
        ctx,
        root,
        precision,
        "verify",
        "edit_check",
        &json!({ "path": root, "symbol": symbol }),
    )
    .await?;
    if let Some(McpAttempt::Ok(out)) = attempt
        && !out.text.trim().is_empty()
    {
        let mut metadata = mcp_metadata(
            "verify",
            &out.stderr,
            &json!({ "mode": "edit_check", "symbol": symbol }),
        );
        record_scip_meta(&mut metadata, precision, used_scip);
        return Ok(Some(
            ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata),
        ));
    }
    Ok(None)
}

async fn verify_native_fallback(
    ctx: &ToolContext,
    target_path: &Path,
    root: &Path,
    raw_q: &str,
) -> Result<ToolResult, ToolError> {
    let is_test_gate = raw_q.is_empty()
        || raw_q.eq_ignore_ascii_case("test_gate")
        || raw_q.eq_ignore_ascii_case("gate")
        || raw_q.starts_with("test_gate:")
        || raw_q.starts_with("gate:");
    if !is_test_gate {
        return Err(ToolError::new(
            "Operation 'verify' requires `ripwire` binary for natural-language claim verification (use `query=\"test_gate\"` for native impacted-test lookup).",
        ));
    }
    let explicit = raw_q
        .strip_prefix("test_gate:")
        .or_else(|| raw_q.strip_prefix("gate:"))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let csv = if let Some(s) = explicit {
        s.to_string()
    } else {
        detect_git_changed_csv(root).await
    };
    if csv.trim().is_empty() {
        return Ok(ToolResult::text(
            "Verify test_gate (native fallback): no modified source files detected.",
        )
        .with_metadata(json!({
            "operation": "verify",
            "mode": "test_gate",
            "engine": "native",
            "fallback_reason": "ripwire binary not found on PATH",
        })));
    }
    let (mut out, count) = native_affected(ctx, target_path, &csv, 50)?;
    let mut metadata = json!({
        "operation": "verify",
        "mode": "test_gate",
        "engine": "native",
        "files": csv,
        "affected_tests": count,
    });
    add_fallback_metadata(&mut out, &mut metadata, true, None, None);
    Ok(ToolResult::text(out).with_metadata(metadata))
}

fn native_stray_scan(
    ctx: &ToolContext,
    root: &Path,
    kind_filter: Option<&str>,
    limit: usize,
) -> Result<(String, usize), ToolError> {
    let filter = kind_filter.map(str::trim).filter(|s| !s.is_empty());
    let files = collect_code_files(ctx, root)?;
    let mut grouped: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut total = 0usize;
    for path in files {
        let Ok(content) = read_bounded_file(&path) else {
            continue;
        };
        let rel = relative_to(&ctx.directory, &path);
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            for marker in ["TODO", "FIXME", "HACK", "XXX"] {
                if trimmed.contains(marker) {
                    if let Some(f) = filter
                        && !trimmed
                            .to_ascii_lowercase()
                            .contains(&f.to_ascii_lowercase())
                    {
                        continue;
                    }
                    grouped
                        .entry(marker)
                        .or_default()
                        .push(format!("  {rel}:{:<4} {trimmed}", idx + 1));
                    total += 1;
                    break;
                }
            }
            if total >= limit {
                break;
            }
        }
        if total >= limit {
            break;
        }
    }
    let mut out = format!("Stray markers ({total} hits):\n");
    for (marker, rows) in grouped {
        let _ = writeln!(out, "[{marker}]");
        for row in rows {
            out.push_str(&row);
            out.push('\n');
        }
    }
    Ok((out, total))
}
