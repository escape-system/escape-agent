//! Discovery, verification, and structural audit operations powered by
//! `ripwire` (`exemplar`, `owners`, `mentions`, `whereis`, `stray`, `awareness`,
//! `path_between`, `verify`) with pure-Rust native fallbacks.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use ignore::WalkBuilder;
use serde_json::{Map, Value, json};
use tokio::process::Command;

use super::super::CodeMapTool;
use super::super::files::{collect_code_files, read_bounded_file, relative_to};
use super::super::native_index::{native_affected, native_connect, native_symbol, tree_root_for};
use super::super::precision::{PrecisionMode, append_lsp_precision, scip_for_mode};
use super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, find_ripwire_binary,
    run_ripwire_args_with_allowed_exit, trimmed_stderr,
};
use super::exec_batch::{detect_git_changed_csv, parse_connect_endpoints, truncate_budget};
use super::exec_query::attempt_failure_info;
use super::mcp::{
    McpAttempt, add_fallback_metadata, finalize_precision, mcp_metadata, record_scip_meta,
    run_mcp_mode, timeout_error,
};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_path_between(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let (from, to) = parse_connect_endpoints(query).ok_or_else(|| {
            ToolError::new(
                "Operation 'path_between' requires two symbol endpoints in `query`, e.g. `A -> B`",
            )
        })?;
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "path_between",
            "path_between",
            &json!({ "path": root, "from": from, "to": to }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata(
                "path_between",
                &out.stderr,
                &json!({ "from": from, "to": to }),
            );
            let mut text = compact_ripwire_cli_output(&out.text);
            record_scip_meta(&mut metadata, precision, used_scip);
            append_lsp_precision(
                ctx,
                target_path,
                "path_between",
                &from,
                precision,
                &mut text,
                &mut metadata,
            )
            .await;
            return Ok(ToolResult::text(text).with_metadata(metadata));
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, hops) = native_connect(ctx, target_path, &from, &to)?;
        let mut metadata = json!({
            "operation": "path_between",
            "engine": "native",
            "from": from,
            "to": to,
            "hops": hops,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(finalize_precision(
            ctx,
            target_path,
            "path_between",
            &from,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    pub(in crate::code_map) async fn execute_awareness(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let q = query.map(str::trim).filter(|s| !s.is_empty());
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        args.insert("limit".to_string(), json!(limit));
        let seed_csv = if let Some(files) = q {
            args.insert("files".to_string(), json!(files));
            files.to_string()
        } else {
            let detected = detect_git_changed_csv(&root).await;
            if !detected.is_empty() {
                args.insert("files".to_string(), json!(detected));
            }
            detected
        };

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "awareness",
            "situational_awareness",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata =
                mcp_metadata("awareness", &out.stderr, &json!({ "seeds": seed_csv }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        if seed_csv.is_empty() {
            let mut out = "No modified git files detected for situational awareness; pass comma-separated changed file paths in `query`.".to_string();
            let mut metadata = json!({
                "operation": "awareness",
                "engine": "native",
                "tests": 0,
            });
            add_fallback_metadata(
                &mut out,
                &mut metadata,
                find_ripwire_binary().is_none(),
                failure,
                stderr,
            );
            return Ok(ToolResult::text(out).with_metadata(metadata));
        }

        let (mut text, tests) = native_affected(ctx, target_path, &seed_csv, limit)?;
        let mut metadata = json!({
            "operation": "awareness",
            "engine": "native",
            "seeds": seed_csv,
            "tests": tests,
        });
        record_scip_meta(&mut metadata, precision, false);
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_exemplar(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        max_tokens: usize,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let q = query.trim();
        let mut args = Map::new();
        args.insert("path".to_string(), json!(root));
        let is_kind = matches!(q, "fn" | "method" | "class" | "struct" | "iface" | "var");
        if is_kind {
            args.insert("kind".to_string(), json!(q));
        } else {
            args.insert("task".to_string(), json!(q));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "exemplar",
            "exemplar",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let compacted = compact_ripwire_cli_output(&out.text);
            let budgeted = truncate_budget(&compacted, max_tokens.saturating_mul(4));
            let mut metadata = mcp_metadata("exemplar", &out.stderr, &json!({ "query": q }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(ToolResult::text(budgeted).with_metadata(metadata));
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, count) = super::super::native_index::native_pack_task(
            ctx,
            target_path,
            q,
            max_tokens,
            limit.min(8),
        )?;
        let mut metadata = json!({
            "operation": "exemplar",
            "engine": "native",
            "query": q,
            "matches": count,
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

    pub(in crate::code_map) async fn execute_owners(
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
        if let Some(sym) = query.map(str::trim).filter(|s| !s.is_empty()) {
            args.insert("symbol".to_string(), json!(sym));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "owners",
            "owners",
            &Value::Object(args),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("owners", &out.stderr, &json!({}));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let git_target = if target_path.exists() {
            relative_to(&root, target_path)
        } else {
            ".".to_string()
        };
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&root).args([
            "shortlog",
            "-sne",
            "--no-merges",
            "HEAD",
            "--",
            &git_target,
        ]);
        let mut out = match cmd.output().await {
            Ok(res) if res.status.success() => {
                let txt = String::from_utf8_lossy(&res.stdout);
                let lines: Vec<&str> = txt.lines().take(limit).collect();
                if lines.is_empty() {
                    format!("No git authorship history for {git_target}.")
                } else {
                    format!(
                        "Owners for {git_target} (git shortlog):\n{}",
                        lines.join("\n")
                    )
                }
            }
            _ => format!("Git authorship unavailable for {git_target}."),
        };
        let mut metadata = json!({
            "operation": "owners",
            "engine": "native",
            "target": git_target,
        });
        add_fallback_metadata(
            &mut out,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(out).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_mentions(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "mentions",
            "mentions",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata("mentions", &out.stderr, &json!({ "query": query }));
            record_scip_meta(&mut metadata, precision, used_scip);
            return Ok(
                ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
            );
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, hits) = native_markdown_mentions(ctx, &root, query, limit)?;
        let mut metadata = json!({
            "operation": "mentions",
            "engine": "native",
            "query": query,
            "matches": hits,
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

    pub(in crate::code_map) async fn execute_whereis(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "whereis",
            "whereis",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let metadata = mcp_metadata("whereis", &out.stderr, &json!({ "query": query }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "whereis",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (sym_text, sym_hits) = native_symbol(ctx, target_path, query, limit)?;
        let ref_res = Self::execute_references_native(ctx, target_path, query, limit)?;
        let mut combined = format!(
            "Definitions:\n{sym_text}\n\nReferences:\n{}",
            ref_res.output.unwrap_or_default()
        );
        let mut metadata = json!({
            "operation": "whereis",
            "engine": "native",
            "query": query,
            "definitions": sym_hits,
        });
        add_fallback_metadata(
            &mut combined,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(ToolResult::text(combined).with_metadata(metadata))
    }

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
        if let Some(sym) = raw_q.strip_prefix("edit_check:") {
            let symbol = sym.trim();
            let (attempt, used_scip) = run_mcp_mode(
                ctx,
                &root,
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
                return Ok(
                    ToolResult::text(compact_ripwire_cli_output(&out.text)).with_metadata(metadata)
                );
            }
        }

        let Some(binary) = find_ripwire_binary() else {
            return Err(ToolError::new(
                "Operation 'verify' requires `ripwire` binary for claim/test-gate verification.",
            ));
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

fn native_markdown_mentions(
    ctx: &ToolContext,
    root: &Path,
    symbol: &str,
    limit: usize,
) -> Result<(String, usize), ToolError> {
    let needle = format!("`{symbol}`");
    let walker = WalkBuilder::new(root)
        .standard_filters(true)
        .hidden(true)
        .parents(true)
        .build();
    let mut hits = Vec::new();
    for entry in walker {
        if let Some(ref cancel) = ctx.cancel
            && cancel.is_cancelled()
        {
            return Err(ToolError::new("Tool execution cancelled"));
        }
        let Ok(entry) = entry else { continue };
        let p = entry.path();
        if !p.is_file() || p.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Ok(text) = read_bounded_file(p) else {
            continue;
        };
        let rel = relative_to(&ctx.directory, p);
        for (idx, line) in text.lines().enumerate() {
            if line.contains(&needle) {
                hits.push(format!("  {rel}:{:<4} {}", idx + 1, line.trim()));
                if hits.len() >= limit {
                    break;
                }
            }
        }
        if hits.len() >= limit {
            break;
        }
    }
    let total = hits.len();
    let out = if hits.is_empty() {
        format!("No Markdown backtick mentions found for `{symbol}`.")
    } else {
        format!(
            "Markdown mentions for `{symbol}` ({total} hits):\n{}",
            hits.join("\n")
        )
    };
    Ok((out, total))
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
