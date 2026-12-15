use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use grep_regex::RegexMatcherBuilder;
use grep_searcher::Searcher;
use grep_searcher::sinks::UTF8;
use ignore::WalkBuilder;
use serde_json::json;

use super::super::super::CodeMapTool;
use super::super::super::files::{
    TempScratchFile, collect_code_files, read_bounded_file, relative_to,
};
use super::super::super::native_index::{native_map, native_outline, tree_root_for};
use super::super::super::precision::PrecisionMode;
use super::super::super::radar::partition_task_with_precision;
use super::super::super::ripwire::find_ripwire_binary;
use super::super::exec_batch::truncate_budget;
use super::run_cli_op;
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(in crate::code_map) async fn execute_exercises(
        ctx: &ToolContext,
        target_path: &Path,
        test_file: &str,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        if let Some(binary) = find_ripwire_binary() {
            let args = vec![
                OsString::from(root.as_os_str()),
                OsString::from(format!("--exercises={test_file}")),
                OsString::from(format!("--limit={limit}")),
            ];
            let meta = json!({
                "operation": "exercises",
                "engine": "ripwire",
                "transport": "cli",
                "test_file": test_file,
            });
            return run_cli_op(
                ctx,
                &root,
                &binary,
                "exercises",
                args,
                2000,
                PrecisionMode::Fast,
                meta,
            )
            .await;
        }
        let abs = Path::new(test_file);
        let target = if abs.is_absolute() {
            abs.to_path_buf()
        } else {
            root.join(test_file)
        };
        CodeMapTool::execute_outline(ctx, &target, limit)
    }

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
        if let Some(binary) = find_ripwire_binary() {
            if let Some(refs) = q.strip_prefix("merge:") {
                let args = vec![
                    OsString::from(root.as_os_str()),
                    OsString::from(format!("--merge-scout={}", refs.trim())),
                ];
                let meta = json!({
                    "operation": "plan_lanes",
                    "mode": "merge_scout",
                    "engine": "ripwire",
                    "transport": "cli",
                });
                return run_cli_op(
                    ctx,
                    &root,
                    &binary,
                    "plan_lanes",
                    args,
                    max_tokens,
                    precision,
                    meta,
                )
                .await;
            }
            if let Some(lines) = brief_lines.filter(|l| !l.is_empty()) {
                let payload = format!("{}\n", lines.join("\n"));
                let tmp = TempScratchFile::write_new("oc-brief", ".txt", payload.as_bytes())?;
                let args = vec![
                    OsString::from(root.as_os_str()),
                    OsString::from("--plan-lanes"),
                    OsString::from(format!("--brief={}", tmp.path().display())),
                ];
                let meta = json!({
                    "operation": "plan_lanes",
                    "mode": "brief",
                    "lanes": lines.len(),
                    "engine": "ripwire",
                    "transport": "cli",
                });
                return run_cli_op(
                    ctx,
                    &root,
                    &binary,
                    "plan_lanes",
                    args,
                    max_tokens,
                    precision,
                    meta,
                )
                .await;
            }
            let n = partitions.unwrap_or(2);
            let task = if q.is_empty() {
                "Split workspace changes across lanes"
            } else {
                q
            };
            let args = vec![
                OsString::from(root.as_os_str()),
                OsString::from(format!("--plan-lanes={n}")),
                OsString::from(format!("--task={task}")),
            ];
            let meta = json!({
                "operation": "plan_lanes",
                "mode": "task",
                "lanes": n,
                "engine": "ripwire",
                "transport": "cli",
            });
            return run_cli_op(
                ctx,
                &root,
                &binary,
                "plan_lanes",
                args,
                max_tokens,
                precision,
                meta,
            )
            .await;
        }
        let n = partitions
            .or_else(|| brief_lines.map(<[String]>::len))
            .unwrap_or(2)
            .clamp(2, 16);
        let part =
            partition_task_with_precision(ctx, target_path, q, n, max_tokens, precision).await?;
        Ok(
            ToolResult::text(part.format_for_tool()).with_metadata(json!({
                "operation": "plan_lanes",
                "engine": "native",
                "lanes": n,
            })),
        )
    }

    pub(in crate::code_map) async fn execute_layout(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let Some(binary) = find_ripwire_binary() else {
            return Err(ToolError::new(
                "Operation 'layout' requires `ripwire` binary on PATH.",
            ));
        };
        let q = query.trim();
        let flag = if q.eq_ignore_ascii_case("affinity") {
            "--field-affinity".to_owned()
        } else if let Some(sym) = q.strip_prefix("affinity:") {
            let s = sym.trim();
            if s.is_empty() {
                "--field-affinity".to_owned()
            } else {
                format!("--field-affinity={s}")
            }
        } else {
            format!("--layout={q}")
        };
        let args = vec![OsString::from(root.as_os_str()), OsString::from(flag)];
        let meta = json!({
            "operation": "layout",
            "engine": "ripwire",
            "transport": "cli",
            "query": q,
        });
        run_cli_op(
            ctx,
            &root,
            &binary,
            "layout",
            args,
            2400,
            PrecisionMode::Fast,
            meta,
        )
        .await
    }

    pub(in crate::code_map) async fn execute_overview(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        max_tokens: usize,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let mode = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("report");
        if let Some(binary) = find_ripwire_binary() {
            let mut args = vec![OsString::from(root.as_os_str())];
            match mode {
                "tree" => {
                    args.push(OsString::from("--tree"));
                    args.push(OsString::from(format!("--top-k={limit}")));
                }
                "external" | "external_surface" => {
                    args.push(OsString::from("--external-surface"));
                    args.push(OsString::from(format!("--limit={limit}")));
                }
                "mermaid" => args.push(OsString::from("--mermaid")),
                "lint" => {
                    args.push(OsString::from("--lint"));
                    args.push(OsString::from(format!("--limit={limit}")));
                }
                "doctor" => args.push(OsString::from("--doctor")),
                "notes" => args.push(OsString::from("--notes")),
                "skipped" => args.push(OsString::from("--skipped")),
                _ => args.push(OsString::from("--report")),
            }
            let meta = json!({
                "operation": "overview",
                "mode": mode,
                "engine": "ripwire",
                "transport": "cli",
            });
            return run_cli_op(
                ctx,
                &root,
                &binary,
                "overview",
                args,
                max_tokens,
                PrecisionMode::Fast,
                meta,
            )
            .await;
        }
        let text = match mode {
            "tree" => native_outline(ctx, target_path, limit)?.0,
            _ => native_map(ctx, target_path, "", None, max_tokens, limit)?.0,
        };
        Ok(ToolResult::text(text).with_metadata(json!({
            "operation": "overview",
            "mode": mode,
            "engine": "native",
        })))
    }
}

pub(super) fn native_markdown_recall(
    ctx: &ToolContext,
    target_path: &Path,
    query: &str,
    max_tokens: usize,
    limit: usize,
) -> (String, usize) {
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::to_ascii_lowercase)
        .filter(|s| s.len() >= 2)
        .collect();
    let root = tree_root_for(ctx, target_path);
    let walker = WalkBuilder::new(&root)
        .standard_filters(true)
        .hidden(true)
        .parents(true)
        .build();
    let mut scored = Vec::new();
    for entry in walker.flatten() {
        let p = entry.path();
        if !p.is_file()
            || !matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("md" | "markdown")
            )
        {
            continue;
        }
        let Ok(body) = read_bounded_file(p) else {
            continue;
        };
        let lower = body.to_ascii_lowercase();
        let score: usize = if terms.is_empty() {
            1
        } else {
            terms
                .iter()
                .map(|t| lower.matches(t.as_str()).count())
                .sum()
        };
        if score > 0 {
            scored.push((score, relative_to(&ctx.directory, p), body));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let max_chars = max_tokens.saturating_mul(4).max(400);
    let mut out = String::new();
    let total = scored.len().min(limit);
    for (score, rel, body) in scored.into_iter().take(limit) {
        let _ = writeln!(out, "## {rel} (score={score})\n{body}\n");
        if out.len() >= max_chars {
            out = truncate_budget(&out, max_chars);
            break;
        }
    }
    if out.is_empty() {
        out = format!("No matching Markdown documents for \"{query}\".");
    }
    (out, total)
}

pub(super) fn native_pattern_search(
    ctx: &ToolContext,
    target_path: &Path,
    pattern: &str,
    and_lit: Option<&str>,
    not_lit: Option<&str>,
    is_regex: bool,
    limit: usize,
) -> Result<(String, usize), ToolError> {
    let matcher = if is_regex {
        Some(
            RegexMatcherBuilder::new()
                .multi_line(false)
                .build(pattern)
                .map_err(|e| ToolError::new(format!("Invalid regex: {e}")))?,
        )
    } else {
        None
    };
    let files = collect_code_files(ctx, target_path)?;
    let mut hits = Vec::new();
    let mut searcher = Searcher::new();
    for path in files {
        let Ok(content) = read_bounded_file(&path) else {
            continue;
        };
        let rel = relative_to(&ctx.directory, &path);
        for (idx, line) in content.lines().enumerate() {
            let line_hit = if let Some(ref rx) = matcher {
                let mut found = false;
                let _ = searcher.search_slice(
                    rx,
                    line.as_bytes(),
                    UTF8(|_, _| {
                        found = true;
                        Ok(false)
                    }),
                );
                found
            } else {
                line.contains(pattern)
            };
            if !line_hit {
                continue;
            }
            if let Some(a) = and_lit
                && !line.contains(a)
            {
                continue;
            }
            if let Some(n) = not_lit
                && line.contains(n)
            {
                continue;
            }
            hits.push(format!("  {rel}:{:<4} {}", idx + 1, line.trim()));
            if hits.len() >= limit {
                break;
            }
        }
        if hits.len() >= limit {
            break;
        }
    }
    let count = hits.len();
    let out = if hits.is_empty() {
        format!("No pattern matches for \"{pattern}\".")
    } else {
        format!(
            "Pattern matches for \"{pattern}\" ({count} hits):\n{}",
            hits.join("\n")
        )
    };
    Ok((out, count))
}
