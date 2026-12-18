use std::path::Path;

use serde_json::{Value, json};

use super::super::super::CodeMapTool;
use super::super::super::files::relative_to;
use super::super::super::native_index::{relative_scope, tree_root_for};
use super::super::super::precision::PrecisionMode;
use super::super::super::ripwire::{find_ripwire_binary, trimmed_stderr};
use super::super::exec_batch::{format_grep_json, format_uses_xml};
use super::super::exec_query::attempt_failure_info;
use super::super::mcp::{
    McpAttempt, add_fallback_metadata, finalize_precision, matches_scope, mcp_metadata, run_mcp,
    run_mcp_mode,
};
use crate::{ToolContext, ToolError, ToolResult};

fn format_referencing_symbols_json(
    ctx: &ToolContext,
    root: &Path,
    rel_scope: Option<&str>,
    query: &str,
    raw: &str,
    limit: usize,
) -> Option<(String, usize)> {
    if let Some((xml_out, count)) = format_uses_xml(ctx, root, rel_scope, query, raw) {
        return Some((xml_out, count));
    }
    let val: Value = serde_json::from_str(raw).ok()?;
    let items = ["refs", "references", "results", "uses"]
        .into_iter()
        .find_map(|k| val.get(k).and_then(Value::as_array))?;
    let mut rows = Vec::new();
    for item in items {
        let rel = item
            .get("file")
            .or_else(|| item.get("p"))
            .or_else(|| item.get("path"))
            .and_then(Value::as_str);
        let Some(rel_raw) = rel else { continue };
        let file_only = rel_raw.rsplit_once(':').map_or(rel_raw, |(f, _)| f);
        if !matches_scope(file_only, rel_scope) {
            continue;
        }
        let line = item
            .get("line")
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
            .or_else(|| rel_raw.rsplit_once(':').map(|(_, l)| l.to_string()))
            .unwrap_or_else(|| "1".to_string());
        let role = item
            .get("role")
            .or_else(|| item.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("ref");
        let in_id = item
            .get("in_id")
            .or_else(|| item.get("enclosing"))
            .or_else(|| item.get("caller"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let display_rel = relative_to(&ctx.directory, &root.join(file_only));
        if in_id.is_empty() {
            rows.push(format!("  {display_rel}:{line:<4} [{role}]"));
        } else {
            rows.push(format!("  {display_rel}:{line:<4} [{role}] in {in_id}"));
        }
        if rows.len() >= limit {
            break;
        }
    }
    (!rows.is_empty()).then(|| {
        let total = rows.len();
        (
            format!(
                "References to \"{query}\" ({total} hits):\n{}",
                rows.join("\n")
            ),
            total,
        )
    })
}

#[allow(clippy::too_many_arguments)]
async fn finish_mcp_ref_hit(
    ctx: &ToolContext,
    target_path: &Path,
    query: &str,
    precision: PrecisionMode,
    used_scip: bool,
    stderr: &[u8],
    formatted: String,
    matches: usize,
) -> ToolResult {
    let meta = mcp_metadata(
        "references",
        stderr,
        &json!({ "query": query, "matches": matches }),
    );
    finalize_precision(
        ctx,
        target_path,
        "references",
        query,
        precision,
        used_scip,
        formatted,
        meta,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn try_mcp_scoped_and_grep_refs(
    ctx: &ToolContext,
    target_path: &Path,
    root: &Path,
    rel_scope: Option<&str>,
    query: &str,
    limit: usize,
    precision: PrecisionMode,
    used_scip: bool,
) -> Result<Option<ToolResult>, ToolError> {
    if rel_scope.is_some()
        && target_path.is_dir()
        && let (Some(McpAttempt::Ok(scoped_out)), scoped_scip) = run_mcp_mode(
            ctx,
            target_path,
            precision,
            "references",
            "uses",
            &json!({ "path": target_path, "symbol": query, "limit": limit }),
        )
        .await?
        && let Some((formatted, matches)) =
            format_uses_xml(ctx, target_path, None, query, &scoped_out.text)
        && matches > 0
    {
        return Ok(Some(
            finish_mcp_ref_hit(
                ctx,
                target_path,
                query,
                precision,
                scoped_scip,
                &scoped_out.stderr,
                formatted,
                matches,
            )
            .await,
        ));
    }

    if let Some(McpAttempt::Ok(grep_out)) = run_mcp(
        ctx,
        root,
        "references",
        "grep",
        &json!({ "path": root, "pattern": query, "limit": limit, "in": "any" }),
    )
    .await?
        && let Some((formatted, matches)) =
            format_grep_json(ctx, root, rel_scope, query, &grep_out.text, limit)
        && matches > 0
    {
        return Ok(Some(
            finish_mcp_ref_hit(
                ctx,
                target_path,
                query,
                precision,
                used_scip,
                &grep_out.stderr,
                formatted,
                matches,
            )
            .await,
        ));
    }
    Ok(None)
}

async fn try_mcp_references(
    ctx: &ToolContext,
    target_path: &Path,
    root: &Path,
    rel_scope: Option<&str>,
    query: &str,
    limit: usize,
    precision: PrecisionMode,
) -> Result<(Option<ToolResult>, Option<String>, Option<String>), ToolError> {
    let (attempt, used_scip) = run_mcp_mode(
        ctx,
        root,
        precision,
        "references",
        "uses",
        &json!({ "path": root, "symbol": query, "limit": limit }),
    )
    .await?;

    let Some(McpAttempt::Ok(uses_out)) = attempt else {
        let (f, e) = attempt_failure_info(attempt.as_ref());
        return Ok((None, f, e));
    };

    if let Some((formatted, matches)) = format_uses_xml(ctx, root, rel_scope, query, &uses_out.text)
        && matches > 0
    {
        let hit = finish_mcp_ref_hit(
            ctx,
            target_path,
            query,
            precision,
            used_scip,
            &uses_out.stderr,
            formatted,
            matches,
        )
        .await;
        return Ok((Some(hit), None, None));
    }

    if let (Some(McpAttempt::Ok(refs_out)), refs_scip) = run_mcp_mode(
        ctx,
        root,
        precision,
        "references",
        "find_referencing_symbols",
        &json!({ "path": root, "symbol": query, "limit": limit }),
    )
    .await?
        && let Some((formatted, matches)) =
            format_referencing_symbols_json(ctx, root, rel_scope, query, &refs_out.text, limit)
    {
        let hit = finish_mcp_ref_hit(
            ctx,
            target_path,
            query,
            precision,
            refs_scip || used_scip,
            &refs_out.stderr,
            formatted,
            matches,
        )
        .await;
        return Ok((Some(hit), None, None));
    }

    if let Some(hit) = try_mcp_scoped_and_grep_refs(
        ctx,
        target_path,
        root,
        rel_scope,
        query,
        limit,
        precision,
        used_scip,
    )
    .await?
    {
        return Ok((Some(hit), None, None));
    }

    Ok((
        None,
        Some("ripwire references/grep returned no matching hits".to_string()),
        trimmed_stderr(&uses_out.stderr),
    ))
}

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_references(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
        limit: usize,
        precision: PrecisionMode,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let rel_scope = relative_scope(&root, target_path);

        let (mcp_hit, fallback_failure, fallback_stderr) = try_mcp_references(
            ctx,
            target_path,
            &root,
            rel_scope.as_deref(),
            query,
            limit,
            precision,
        )
        .await?;
        if let Some(hit) = mcp_hit {
            return Ok(hit);
        }

        let ctx_owned = ctx.clone();
        let target_owned = target_path.to_path_buf();
        let query_owned = query.to_owned();
        let res = tokio::task::spawn_blocking(move || {
            Self::execute_references_native(&ctx_owned, &target_owned, &query_owned, limit)
        })
        .await
        .map_err(|e| ToolError::new(format!("References task failed: {e}")))??;
        let mut out = res.output.unwrap_or_default();
        let mut metadata = res
            .metadata
            .unwrap_or_else(|| json!({ "operation": "references" }));
        add_fallback_metadata(
            &mut out,
            &mut metadata,
            find_ripwire_binary().is_none(),
            fallback_failure,
            fallback_stderr,
        );
        Ok(finalize_precision(
            ctx,
            target_path,
            "references",
            query,
            precision,
            false,
            out,
            metadata,
        )
        .await)
    }
}
