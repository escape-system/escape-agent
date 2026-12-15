use std::ffi::OsString;
use std::path::Path;

use serde_json::json;

use super::super::super::CodeMapTool;
use super::super::super::native_index::{
    native_communities, native_pack_task, relative_scope, tree_root_for,
};
use super::super::super::precision::{PrecisionMode, discover_scip_index, scip_for_mode};
use super::super::super::radar::partition_task_with_precision;
use super::super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, find_ripwire_binary, run_ripwire_args,
    trimmed_stderr,
};
use super::super::exec_batch::truncate_budget;
use super::super::mcp::{
    McpAttempt, add_fallback_metadata, finalize_precision, mcp_metadata, record_scip_meta,
    run_mcp_mode, timeout_error,
};
use super::attempt_failure_info;
use crate::{ToolContext, ToolError, ToolResult};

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
            "<communities filter=\"{}\">\n{}\n</communities>",
            crate::code_map::files::xml_attr(filter),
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
        precision.uses_scip() && discover_scip_index(&tree_root_for(ctx, target_path)).is_some(),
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
    #[allow(clippy::too_many_arguments)]
    pub(in crate::code_map) async fn execute_pack_task(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        max_tokens: usize,
        limit: usize,
        partitions: Option<usize>,
        adaptive: bool,
        with_graph: bool,
        sections: bool,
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

        if (adaptive || with_graph || sections)
            && let Some(hit) = try_pack_task_cli(
                ctx,
                target_path,
                &root,
                query,
                &scoped_task,
                max_tokens,
                adaptive,
                with_graph,
                sections,
                precision,
            )
            .await?
        {
            return Ok(hit);
        }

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
}

#[allow(clippy::too_many_arguments)]
async fn try_pack_task_cli(
    ctx: &ToolContext,
    target_path: &Path,
    root: &Path,
    query: &str,
    scoped_task: &str,
    max_tokens: usize,
    adaptive: bool,
    with_graph: bool,
    sections: bool,
    precision: PrecisionMode,
) -> Result<Option<ToolResult>, ToolError> {
    let Some(binary) = find_ripwire_binary() else {
        return Ok(None);
    };
    let mut args = vec![
        OsString::from(root.as_os_str()),
        OsString::from(format!("--for={scoped_task}")),
        OsString::from(format!("--token-budget={max_tokens}")),
    ];
    if adaptive {
        args.push(OsString::from("--adaptive"));
    }
    if with_graph {
        args.push(OsString::from("--with-graph"));
    }
    if sections {
        args.push(OsString::from("--sections=lego,compose"));
    }
    let scip = scip_for_mode(root, precision);
    if let Some(scip_path) = scip.as_ref() {
        args.push(OsString::from(format!("--scip={}", scip_path.display())));
    }
    let cancel = ctx.cancel.clone().unwrap_or_default();
    let cli_res = tokio::select! {
        () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
        res = run_ripwire_args(&binary, &args) => res,
    };
    match cli_res {
        Ok(run) => {
            let compacted = compact_ripwire_cli_output(&run.stdout);
            if compacted.trim().is_empty() {
                return Ok(None);
            }
            let mut metadata = json!({
                "operation": "pack_task",
                "engine": "ripwire",
                "transport": "cli",
                "query": query,
                "token_budget": max_tokens,
                "adaptive": adaptive,
                "with_graph": with_graph,
                "sections": sections,
            });
            if let Some(err) = trimmed_stderr(&run.stderr) {
                metadata["ripwire_stderr"] = json!(err);
            }
            record_scip_meta(&mut metadata, precision, scip.is_some());
            let res = finalize_precision(
                ctx,
                target_path,
                "pack_task",
                query,
                precision,
                scip.is_some(),
                truncate_budget(&compacted, max_tokens.saturating_mul(4).max(400)),
                metadata,
            )
            .await;
            Ok(Some(res))
        }
        Err(RipwireFailure::Timeout { timeout }) => Err(timeout_error("pack_task", timeout)),
        Err(_) => Ok(None),
    }
}
