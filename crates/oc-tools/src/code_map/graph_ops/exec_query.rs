//! Query-shaped `code_map` operations: `pack_task`, `communities`, `symbol`,
//! `expand`, `impact`, `connect`, `affected` and `trace`.

use std::ffi::OsString;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::super::CodeMapTool;
use super::super::native_index::{
    native_affected, native_communities, native_connect, native_expand, native_impact,
    native_pack_task, native_symbol, native_trace, relative_scope, tree_root_for,
};
use super::super::precision::{PrecisionMode, append_lsp_precision};
use super::super::radar::partition_task_with_precision;
use super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, find_ripwire_binary, run_ripwire_args,
    trimmed_stderr,
};
use super::exec_batch::{
    detect_git_changed_csv, extract_handle_from_find_symbol, format_fetch_body_json,
    format_find_symbol_json, parse_connect_endpoints_list, resolve_direct_handle, truncate_budget,
};
use super::mcp::{
    McpAttempt, add_fallback_metadata, build_mcp_result, finalize_precision, mcp_metadata,
    record_scip_meta, run_mcp_mode, timeout_error,
};
use crate::{ToolContext, ToolError, ToolResult};

pub(super) fn attempt_failure_info(
    attempt: Option<&McpAttempt>,
) -> (Option<String>, Option<String>) {
    match attempt {
        Some(McpAttempt::Ok(out)) => (
            Some("ripwire returned empty or unscoped output".to_string()),
            trimmed_stderr(&out.stderr),
        ),
        Some(McpAttempt::Fallback { error, stderr }) => {
            (Some(error.clone()), trimmed_stderr(stderr))
        }
        Some(McpAttempt::CliOnly { stderr }) => (
            Some("ripwire binary does not support MCP".to_string()),
            trimmed_stderr(stderr),
        ),
        None => (None, None),
    }
}

fn filter_communities_xml(xml: &str, filter: &str) -> Option<String> {
    let needle = filter.to_ascii_lowercase();
    let mut kept = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<c ").or_else(|| rest.find("<community ")) {
        let open_end = rest[start..]
            .find("/>")
            .map(|i| ("/>", i))
            .into_iter()
            .chain(
                rest[start..]
                    .find("</c>")
                    .map(|i| ("</c>", i))
                    .into_iter()
                    .chain(
                        rest[start..]
                            .find("</community>")
                            .map(|i| ("</community>", i)),
                    ),
            );
        let Some((closing, rel_close)) = open_end.min_by_key(|(_, idx)| *idx) else {
            break;
        };
        let end = start + rel_close + closing.len();
        let block = &rest[start..end];
        if block.to_ascii_lowercase().contains(&needle) {
            kept.push(block);
        }
        rest = &rest[end..];
    }
    (!kept.is_empty()).then(|| {
        format!(
            "<communities filter=\"{filter}\">\n{}\n</communities>",
            kept.join("\n")
        )
    })
}

fn trim_xml_preserving_tags(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }
    let truncated = truncate_budget(text, max_chars);
    if ((text.contains("<communities") && !truncated.contains("</communities>"))
        || (text.contains("<communit") && !truncated.contains("</community>")))
        && let Some(last_close) = truncated
            .rfind("</community>")
            .or_else(|| truncated.rfind("/>"))
    {
        let cut = last_close
            + if truncated[last_close..].starts_with("</community>") {
                "</community>".len()
            } else {
                "/>".len()
            };
        return format!(
            "{}\n<!-- truncated cleanly -->\n</communities>",
            &truncated[..cut]
        );
    }
    truncated
}

async fn execute_partitioned_pack(
    ctx: &ToolContext,
    target_path: &Path,
    query: &str,
    part_count: usize,
    max_tokens: usize,
    precision: PrecisionMode,
) -> Result<ToolResult, ToolError> {
    let partitioned =
        partition_task_with_precision(ctx, target_path, query, part_count, max_tokens, precision)
            .await?;
    let text = partitioned.format_for_tool();
    let mut metadata = json!({
        "operation": "pack_task",
        "engine": partitioned.engine,
        "query": query,
        "token_budget": max_tokens,
        "partitions": part_count,
    });
    record_scip_meta(
        &mut metadata,
        precision,
        precision.uses_scip()
            && super::super::precision::discover_scip_index(&tree_root_for(ctx, target_path))
                .is_some(),
    );
    if let (Some(dst), Some(src)) = (
        metadata.as_object_mut(),
        partitioned.metadata_summary().as_object(),
    ) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    Ok(ToolResult::text(text).with_metadata(metadata))
}

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_pack_task(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        max_tokens: usize,
        limit: usize,
        partitions: Option<usize>,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        if let Some(part_count) = partitions {
            return execute_partitioned_pack(
                ctx,
                target_path,
                query,
                part_count,
                max_tokens,
                precision,
            )
            .await;
        }

        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);
        let scoped_task = match &rel_scope {
            Some(rel) => format!("{query} (scope: {rel})"),
            None => query.to_string(),
        };

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "pack_task",
            "explore",
            &json!({
                "path": root,
                "task": scoped_task,
                "budget_tokens": max_tokens,
                "limit": limit,
            }),
        )
        .await?;

        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let compacted = compact_ripwire_cli_output(&out.text);
            let metadata = mcp_metadata(
                "pack_task",
                &out.stderr,
                &json!({ "query": query, "token_budget": max_tokens }),
            );
            return Ok(finalize_precision(
                ctx,
                target_path,
                "pack_task",
                query,
                precision,
                used_scip,
                compacted,
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut out, sigs) = native_pack_task(ctx, target_path, query, max_tokens, limit)?;
        let mut metadata = json!({
            "operation": "pack_task",
            "engine": "native",
            "query": query,
            "token_budget": max_tokens,
            "symbols": sigs,
        });
        add_fallback_metadata(
            &mut out,
            &mut metadata,
            find_ripwire_binary().is_none(),
            failure,
            stderr,
        );
        Ok(finalize_precision(
            ctx,
            target_path,
            "pack_task",
            query,
            precision,
            false,
            out,
            metadata,
        )
        .await)
    }

    pub(in crate::code_map) async fn execute_communities(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        max_tokens: usize,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let binary = find_ripwire_binary();
        let root = tree_root_for(ctx, target_path);
        let mut failure = None;
        let mut stderr_note = None;

        if let Some(bin) = binary.as_ref() {
            let mut args = vec![
                OsString::from(root.as_os_str()),
                OsString::from("--communities"),
            ];
            let non_digit_filter = query
                .map(str::trim)
                .filter(|q| !q.is_empty() && !q.chars().all(|c| c.is_ascii_digit()));
            if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty())
                && q.chars().all(|c| c.is_ascii_digit())
            {
                args.pop();
                args.push(OsString::from(format!("--community={q}")));
            }

            let cancel = ctx.cancel.clone().unwrap_or_default();
            let cli_res = tokio::select! {
                () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
                res = run_ripwire_args(bin, &args) => res,
            };

            match cli_res {
                Ok(run) => {
                    stderr_note = trimmed_stderr(&run.stderr);
                    let trimmed = run.stdout.trim();
                    if trimmed.contains("<communit") {
                        let compacted = compact_ripwire_cli_output(trimmed);
                        let filtered = non_digit_filter
                            .and_then(|f| filter_communities_xml(&compacted, f))
                            .unwrap_or(compacted);
                        let budgeted =
                            trim_xml_preserving_tags(&filtered, max_tokens.saturating_mul(4));
                        let mut metadata = json!({
                            "operation": "communities",
                            "engine": "ripwire",
                            "transport": "cli",
                            "token_budget": max_tokens,
                        });
                        if let Some(err) = stderr_note {
                            metadata["ripwire_stderr"] = json!(err);
                        }
                        return Ok(ToolResult::text(budgeted).with_metadata(metadata));
                    }
                    failure =
                        Some("ripwire --communities returned non-community output".to_string());
                }
                Err(RipwireFailure::Timeout { timeout }) => {
                    return Err(timeout_error("communities", timeout));
                }
                Err(RipwireFailure::Spawn { message }) => {
                    failure = Some(message);
                }
                Err(RipwireFailure::Exit { code, stderr }) => {
                    stderr_note = trimmed_stderr(&stderr);
                    failure = Some(format!(
                        "ripwire exited with status {}",
                        code.map_or_else(|| "signal".to_string(), |c| c.to_string())
                    ));
                }
            }
        }

        let (mut out, modules) = native_communities(ctx, target_path, query, limit)?;
        let mut metadata = json!({
            "operation": "communities",
            "engine": "native",
            "modules": modules,
        });
        add_fallback_metadata(
            &mut out,
            &mut metadata,
            binary.is_none(),
            failure,
            stderr_note,
        );
        Ok(ToolResult::text(out).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_symbol(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "symbol",
            "find_symbol",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && let Some(formatted) =
                format_find_symbol_json(ctx, &root, rel_scope.as_deref(), query, &out.text, limit)
        {
            let metadata = mcp_metadata("symbol", &out.stderr, &json!({ "query": query }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "symbol",
                query,
                precision,
                used_scip,
                formatted,
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, matches) = native_symbol(ctx, target_path, query, limit)?;
        let mut metadata = json!({
            "operation": "symbol",
            "engine": "native",
            "query": query,
            "matches": matches,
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
            "symbol",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    async fn resolve_expand_handle(
        ctx: &ToolContext,
        root: &Path,
        rel_scope: Option<&str>,
        query: &str,
        precision: PrecisionMode,
    ) -> Result<(Option<String>, Option<String>, Option<String>), ToolError> {
        if let Some(h) = resolve_direct_handle(query, rel_scope) {
            return Ok((Some(h), None, None));
        }
        let (sym_attempt, _) = run_mcp_mode(
            ctx,
            root,
            precision,
            "expand",
            "find_symbol",
            &json!({ "path": root, "symbol": query, "limit": 5 }),
        )
        .await?;
        match sym_attempt {
            Some(McpAttempt::Ok(ref sym_out)) => Ok((
                extract_handle_from_find_symbol(&sym_out.text, rel_scope),
                None,
                None,
            )),
            other => {
                let (f, e) = attempt_failure_info(other.as_ref());
                Ok((None, f, e))
            }
        }
    }

    pub(in crate::code_map) async fn execute_expand(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        compress: bool,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);
        let (handle, mut last_failure, mut last_stderr) =
            Self::resolve_expand_handle(ctx, &root, rel_scope.as_deref(), query, precision).await?;

        if let Some(h) = handle {
            let mut args = Map::new();
            args.insert("path".to_string(), json!(root));
            args.insert("handle".to_string(), json!(h));
            if let Some(s) = start_line {
                args.insert("start_line".to_string(), json!(s));
            }
            if let Some(e) = end_line {
                args.insert("end_line".to_string(), json!(e));
            }

            let (body_attempt, used_scip) = run_mcp_mode(
                ctx,
                &root,
                precision,
                "expand",
                "fetch_body",
                &Value::Object(args),
            )
            .await?;
            if let Some(McpAttempt::Ok(out)) = &body_attempt
                && let Some((formatted, file_rel)) =
                    format_fetch_body_json(ctx, &root, &out.text, compress)
            {
                let metadata = mcp_metadata(
                    "expand",
                    &out.stderr,
                    &json!({ "query": query, "file": file_rel, "compress": compress }),
                );
                return Ok(finalize_precision(
                    ctx,
                    target_path,
                    "expand",
                    query,
                    precision,
                    used_scip,
                    formatted,
                    metadata,
                )
                .await);
            }
            let (f, e) = attempt_failure_info(body_attempt.as_ref());
            if f.is_some() {
                last_failure = f;
            }
            if e.is_some() {
                last_stderr = e;
            }
        }

        let (mut text, file_rel) =
            native_expand(ctx, target_path, query, start_line, end_line, compress)?;
        let mut metadata = json!({
            "operation": "expand",
            "engine": "native",
            "query": query,
            "file": file_rel,
            "compress": compress,
        });
        add_fallback_metadata(
            &mut text,
            &mut metadata,
            find_ripwire_binary().is_none(),
            last_failure,
            last_stderr,
        );
        Ok(finalize_precision(
            ctx,
            target_path,
            "expand",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    pub(in crate::code_map) async fn execute_impact(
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
            "impact",
            "impact",
            &json!({ "path": root, "symbol": query, "limit": limit }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let metadata = mcp_metadata("impact", &out.stderr, &json!({ "query": query }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "impact",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, dependents) = native_impact(ctx, target_path, query, limit)?;
        let mut metadata = json!({
            "operation": "impact",
            "engine": "native",
            "query": query,
            "dependents": dependents,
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
            "impact",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }

    pub(in crate::code_map) async fn execute_connect(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        depth: Option<usize>,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let endpoints = parse_connect_endpoints_list(query);
        if endpoints.len() < 2 {
            return Err(ToolError::new(
                "Operation 'connect' requires 2..16 symbol endpoints in `query`, e.g. `A -> B` or `A, B, C`",
            ));
        }
        let from = endpoints[0].clone();
        let to = endpoints[1].clone();

        let root = tree_root_for(ctx, target_path);
        let mut args = json!({ "path": root, "symbols": endpoints });
        if let Some(radius) = depth {
            args["radius"] = json!(radius.clamp(1, 12));
        }
        let (attempt, used_scip) =
            run_mcp_mode(ctx, &root, precision, "connect", "connect", &args).await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut metadata = mcp_metadata(
                "connect",
                &out.stderr,
                &json!({ "from": from, "to": to, "symbols": endpoints }),
            );
            let mut text = compact_ripwire_cli_output(&out.text);
            record_scip_meta(&mut metadata, precision, used_scip);
            append_lsp_precision(
                ctx,
                target_path,
                "connect",
                &from,
                precision,
                &mut text,
                &mut metadata,
            )
            .await;
            if to != from {
                let mut second_meta = json!({});
                append_lsp_precision(
                    ctx,
                    target_path,
                    "connect",
                    &to,
                    precision,
                    &mut text,
                    &mut second_meta,
                )
                .await;
            }
            return Ok(ToolResult::text(text).with_metadata(metadata));
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, hops) = native_connect(ctx, target_path, &from, &to)?;
        let mut metadata = json!({
            "operation": "connect",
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
        record_scip_meta(&mut metadata, precision, false);
        append_lsp_precision(
            ctx,
            target_path,
            "connect",
            &from,
            precision,
            &mut text,
            &mut metadata,
        )
        .await;
        if to != from {
            let mut second_meta = json!({});
            append_lsp_precision(
                ctx,
                target_path,
                "connect",
                &to,
                precision,
                &mut text,
                &mut second_meta,
            )
            .await;
        }
        Ok(ToolResult::text(text).with_metadata(metadata))
    }

    pub(in crate::code_map) async fn execute_affected(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let seed_csv = match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => q.to_string(),
            None => detect_git_changed_csv(&root).await,
        };

        if seed_csv.is_empty() {
            return Ok(ToolResult::text(
                "No modified git files detected; pass comma-separated changed file paths or symbols in `query`.",
            )
            .with_metadata(json!({
                "operation": "affected",
                "engine": "native",
                "tests": 0,
            })));
        }

        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "affected",
            "affected",
            &json!({ "path": root, "files": seed_csv }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let mut res = build_mcp_result(
                "affected",
                compact_ripwire_cli_output(&out.text),
                &out.stderr,
                &json!({ "seeds": seed_csv }),
            );
            if let Some(meta) = res.metadata.as_mut() {
                record_scip_meta(meta, precision, used_scip);
            }
            return Ok(res);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, tests) = native_affected(ctx, target_path, &seed_csv, limit)?;
        let mut metadata = json!({
            "operation": "affected",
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

    pub(in crate::code_map) async fn execute_trace(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        max_tokens: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let (attempt, used_scip) = run_mcp_mode(
            ctx,
            &root,
            precision,
            "trace",
            "from_trace",
            &json!({ "path": root, "trace": query, "budget_tokens": max_tokens }),
        )
        .await?;
        if let Some(McpAttempt::Ok(out)) = &attempt
            && !out.text.trim().is_empty()
        {
            let metadata =
                mcp_metadata("trace", &out.stderr, &json!({ "token_budget": max_tokens }));
            return Ok(finalize_precision(
                ctx,
                target_path,
                "trace",
                query,
                precision,
                used_scip,
                compact_ripwire_cli_output(&out.text),
                metadata,
            )
            .await);
        }
        let (failure, stderr) = attempt_failure_info(attempt.as_ref());

        let (mut text, resolved) = native_trace(ctx, target_path, query, max_tokens)?;
        let mut metadata = json!({
            "operation": "trace",
            "engine": "native",
            "resolved": resolved,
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
            "trace",
            query,
            precision,
            false,
            text,
            metadata,
        )
        .await)
    }
}
