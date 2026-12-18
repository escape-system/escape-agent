use std::fmt::Write as _;
use std::path::Path;

use ignore::WalkBuilder;

use super::super::super::super::files::{read_bounded_file, relative_to};
use super::super::super::super::native_index::tree_root_for;
use super::super::super::exec_batch::truncate_budget;
use crate::{ToolContext, ToolError};

pub(in crate::code_map::graph_ops::exec_advanced) fn native_markdown_recall(
    ctx: &ToolContext,
    target_path: &Path,
    query: &str,
    max_tokens: usize,
    limit: usize,
) -> Result<(String, usize), ToolError> {
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::to_ascii_lowercase)
        .filter(|s| s.len() >= 2)
        .collect();
    let walk_root = if target_path.exists() {
        target_path.to_path_buf()
    } else {
        tree_root_for(ctx, target_path)
    };
    let include_gitignored = crate::search_defaults::code_intel_include_gitignored();
    let include_hidden = crate::search_defaults::include_hidden();
    let walker = WalkBuilder::new(&walk_root)
        .standard_filters(!include_gitignored)
        .hidden(!include_hidden)
        .parents(true)
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"))
        .build();
    let mut scored = Vec::new();
    for entry in walker.flatten() {
        if let Some(ref cancel) = ctx.cancel
            && cancel.is_cancelled()
        {
            return Err(ToolError::new("Tool execution cancelled"));
        }
        let p = entry.path();
        if !p.is_file()
            || crate::sandbox::is_protected_secret_path(p)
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
    Ok((out, total))
}
