use std::path::Path;

use grep_regex::RegexMatcherBuilder;
use grep_searcher::Searcher;
use grep_searcher::sinks::UTF8;

use super::super::super::super::files::{collect_code_files, read_bounded_file, relative_to};
use crate::{ToolContext, ToolError};

#[allow(clippy::too_many_arguments)]
pub(in crate::code_map::graph_ops::exec_advanced) fn native_pattern_search(
    ctx: &ToolContext,
    target_path: &Path,
    pattern: &str,
    and_lit: Option<&str>,
    not_lit: Option<&str>,
    grep_in: Option<&str>,
    context_lines: usize,
    is_regex: bool,
    is_sexp: bool,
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
    let sexp_tokens: Vec<&str> = if is_sexp {
        pattern
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
            .filter(|t| t.len() >= 2 && !t.starts_with('$'))
            .collect()
    } else {
        Vec::new()
    };
    let code_only = grep_in.is_some_and(|g| g.trim() == "code");
    let ctx_n = context_lines.min(10);
    let files = collect_code_files(ctx, target_path)?;
    let mut hits = Vec::new();
    let mut searcher = Searcher::new();
    for path in files {
        let Ok(content) = read_bounded_file(&path) else {
            continue;
        };
        let rel = relative_to(&ctx.directory, &path);
        let lines: Vec<&str> = content.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if code_only {
                let t = line.trim();
                if t.starts_with("//")
                    || t.starts_with('#')
                    || t.starts_with("/*")
                    || t.starts_with('*')
                {
                    continue;
                }
            }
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
            } else if !sexp_tokens.is_empty() {
                sexp_tokens.iter().all(|tok| line.contains(tok))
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
            if ctx_n > 0 {
                let start_c = idx.saturating_sub(ctx_n);
                let end_c = (idx + ctx_n + 1).min(lines.len());
                for (c_idx, ctx_line) in lines[start_c..end_c].iter().enumerate() {
                    let line_num = start_c + c_idx;
                    if line_num != idx {
                        hits.push(format!("    {rel}:{}   {}", line_num + 1, ctx_line.trim()));
                    }
                }
            }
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
