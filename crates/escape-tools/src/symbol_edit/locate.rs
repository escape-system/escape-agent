//! Minimal, cache-free symbol locator for `symbol_edit` (and LSP anchor lookup).
//!
//! Replaces the removed `code_map::native_index` dependency without keeping a
//! workspace cache or call-graph index.

use std::path::{Path, PathBuf};

use crate::code_map::{
    SymbolKind, collect_code_files, parse_symbols, read_bounded_file, relative_scope, relative_to,
    tree_root_for,
};
use crate::{ToolContext, ToolError};

/// Resolved 1-based declaration span for a symbol definition on disk.
#[derive(Debug, Clone)]
pub(crate) struct SymbolLocation {
    pub(crate) abs_path: PathBuf,
    pub(crate) name: String,
    pub(crate) kind: SymbolKind,
    pub(crate) decl_start_line: usize,
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) signature: String,
}

/// Locate a symbol's declaration `(abs_path, 1-based line, 1-based UTF-16 col)`
/// for LSP precision anchoring.
pub(crate) fn locate_symbol_line_col(
    ctx: &ToolContext,
    target_path: &Path,
    query: &str,
) -> Option<(PathBuf, u32, u32)> {
    let locs = find_symbol_locations(ctx, target_path, query).ok()?;
    let loc = locs.first()?;
    let line_1 = loc.decl_start_line.max(1);
    let col_1 = read_bounded_file(&loc.abs_path)
        .ok()
        .and_then(|src| {
            let line_text = src.lines().nth(line_1 - 1)?;
            let short = loc.name.rsplit([':', '.']).next().unwrap_or(&loc.name);
            line_text.find(short).map(|byte_off| {
                line_text[..byte_off]
                    .encode_utf16()
                    .count()
                    .saturating_add(1)
            })
        })
        .unwrap_or(1);
    Some((
        loc.abs_path.clone(),
        u32::try_from(line_1).unwrap_or(u32::MAX),
        u32::try_from(col_1).unwrap_or(1),
    ))
}

/// Resolve matching definitions for `symbol`, `file:symbol`, or `@FILE:LINE`
/// within `target_path` (single file or directory tree).
pub(crate) fn find_symbol_locations(
    ctx: &ToolContext,
    target_path: &Path,
    query: &str,
) -> Result<Vec<SymbolLocation>, ToolError> {
    let root = tree_root_for(ctx, target_path);
    let scope = relative_scope(&root, target_path);
    let files = if target_path.is_file() {
        vec![target_path.to_path_buf()]
    } else {
        collect_code_files(ctx, &root)?
    };

    let q = query.trim();
    if let Some(rest) = q.strip_prefix('@')
        && let Some((file_part, line_str)) = rest.rsplit_once(':')
        && let Ok(line_num) = line_str.trim().parse::<usize>()
    {
        return Ok(find_by_file_line(&root, &files, file_part.trim(), line_num));
    }

    let (file_hint, sym_query) = if let Some((lhs, rhs)) = q.rsplit_once(':')
        && !lhs.is_empty()
        && !rhs.is_empty()
        && !q.contains("::")
        && !rhs.contains(['/', '\\'])
    {
        (Some(lhs.trim()), rhs.trim())
    } else {
        (None, q)
    };

    let needle = sym_query.to_lowercase();
    let mut exact = Vec::new();
    let mut partial = Vec::new();

    for abs_path in files {
        let rel = relative_to(&root, &abs_path);
        if !matches_scope(&rel, scope.as_deref()) {
            continue;
        }
        if let Some(hint) = file_hint {
            let rel_low = rel.to_lowercase();
            let hint_low = hint.replace('\\', "/").to_lowercase();
            if !(rel_low == hint_low || rel_low.ends_with(&hint_low) || rel_low.contains(&hint_low))
            {
                continue;
            }
        }
        let Ok(src) = read_bounded_file(&abs_path) else {
            continue;
        };
        let ext = abs_path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let lines: Vec<&str> = src.lines().collect();
        let parsed = parse_symbols(&src, ext);
        for (idx, sym) in parsed.iter().enumerate() {
            let lower = sym.name.to_lowercase();
            let is_exact = lower == needle;
            let is_partial = !is_exact && lower.contains(&needle);
            if !is_exact && !is_partial {
                continue;
            }
            let next_start = parsed.get(idx + 1).map_or(lines.len().max(sym.line), |n| {
                n.line.saturating_sub(1).max(sym.line)
            });
            let loc = build_location(&abs_path, &src, &lines, ext, sym, next_start);
            if is_exact {
                exact.push(loc);
            } else {
                partial.push(loc);
            }
        }
    }

    Ok(if exact.is_empty() { partial } else { exact })
}

fn find_by_file_line(
    root: &Path,
    files: &[PathBuf],
    file_part: &str,
    line_num: usize,
) -> Vec<SymbolLocation> {
    let needle = file_part.replace('\\', "/").to_lowercase();
    let mut best: Option<(usize, SymbolLocation)> = None;
    let mut nearest: Option<(usize, SymbolLocation)> = None;

    for abs_path in files {
        let rel = relative_to(root, abs_path);
        let rel_low = rel.to_lowercase();
        if !(rel_low == needle || rel_low.ends_with(&needle) || rel_low.contains(&needle)) {
            continue;
        }
        let Ok(src) = read_bounded_file(abs_path) else {
            continue;
        };
        let ext = abs_path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let lines: Vec<&str> = src.lines().collect();
        let parsed = parse_symbols(&src, ext);
        for (idx, sym) in parsed.iter().enumerate() {
            let next_start = parsed.get(idx + 1).map_or(lines.len().max(sym.line), |n| {
                n.line.saturating_sub(1).max(sym.line)
            });
            let loc = build_location(abs_path, &src, &lines, ext, sym, next_start);
            if line_num >= loc.decl_start_line && line_num <= loc.end_line {
                let span = loc.end_line.saturating_sub(loc.decl_start_line);
                if best.as_ref().is_none_or(|(b, _)| span < *b) {
                    best = Some((span, loc));
                }
            } else if loc.decl_start_line <= line_num
                && nearest
                    .as_ref()
                    .is_none_or(|(l, _)| loc.decl_start_line > *l)
            {
                nearest = Some((loc.decl_start_line, loc));
            }
        }
    }

    best.or(nearest)
        .map(|(_, loc)| vec![loc])
        .unwrap_or_default()
}

fn build_location(
    abs_path: &Path,
    src: &str,
    lines: &[&str],
    ext: &str,
    sym: &crate::code_map::Symbol,
    fallback_end: usize,
) -> SymbolLocation {
    let start_line = extend_start_for_docs_and_attrs(lines, ext, sym.line);
    let end_line = compute_refined_end_line(src, ext, sym.line, fallback_end);
    SymbolLocation {
        abs_path: abs_path.to_path_buf(),
        name: sym.name.clone(),
        kind: sym.kind,
        decl_start_line: sym.line,
        start_line,
        end_line,
        signature: sym.signature.clone(),
    }
}

fn matches_scope(rel_path: &str, scope: Option<&str>) -> bool {
    let Some(prefix) = scope else {
        return true;
    };
    rel_path == prefix || rel_path.starts_with(&format!("{prefix}/"))
}

fn extend_start_for_docs_and_attrs(lines: &[&str], ext: &str, decl_line_1: usize) -> usize {
    if decl_line_1 <= 1 || decl_line_1 > lines.len() {
        return decl_line_1;
    }
    let ext_low = ext.to_ascii_lowercase();
    let mut start = decl_line_1;
    let mut idx = decl_line_1 - 2;
    loop {
        let trimmed = lines[idx].trim();
        let attach = match ext_low.as_str() {
            "rs" => {
                trimmed.starts_with("///")
                    || trimmed.starts_with("#[")
                    || (trimmed.ends_with(']')
                        && lines[..=idx]
                            .iter()
                            .rev()
                            .any(|l| l.trim().starts_with("#[")))
            }
            "py" => trimmed.starts_with('@'),
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => {
                trimmed.starts_with('@')
                    || trimmed.starts_with("/**")
                    || trimmed.starts_with('*')
                    || trimmed.ends_with("*/")
            }
            _ => trimmed.starts_with("///"),
        };
        if !attach {
            break;
        }
        start = idx + 1;
        if idx == 0 {
            break;
        }
        idx -= 1;
    }
    start
}

/// String/comment/raw-string/template-literal-aware symbol end line matcher.
fn compute_refined_end_line(
    source: &str,
    ext: &str,
    start_line: usize,
    fallback_end: usize,
) -> usize {
    if matches!(ext.to_ascii_lowercase().as_str(), "py" | "md" | "markdown") {
        return fallback_end;
    }
    let Some(start_byte) = line_byte_offset(source, start_line) else {
        return fallback_end;
    };
    let bytes = source.as_bytes();
    let ext_lower = ext.to_ascii_lowercase();
    let is_rust = ext_lower == "rs";
    let is_js_ts = matches!(
        ext_lower.as_str(),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs"
    );
    let mut i = start_byte;
    let mut depth: i32 = 0;
    let mut saw_open = false;
    let mut in_line_comment = false;
    let mut block_comment_depth: usize = 0;
    let mut in_string: Option<u8> = None;
    let mut raw_string_hashes: Option<usize> = None;
    let mut template_expr_depths: Vec<i32> = Vec::new();
    let mut in_template = false;
    let mut current_line = start_line;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            current_line += 1;
            in_line_comment = false;
            i += 1;
            continue;
        }
        if in_line_comment {
            i += 1;
            continue;
        }
        if block_comment_depth > 0 {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_comment_depth += 1;
                i += 2;
                continue;
            }
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_comment_depth -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(hashes) = raw_string_hashes {
            if b == b'"'
                && bytes[i + 1..].len() >= hashes
                && bytes[i + 1..i + 1 + hashes].iter().all(|c| *c == b'#')
            {
                raw_string_hashes = None;
                i += 1 + hashes;
                continue;
            }
            i += 1;
            continue;
        }
        if in_template {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_template = false;
                i += 1;
                continue;
            }
            if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                in_template = false;
                template_expr_depths.push(depth);
                depth += 1;
                saw_open = true;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(quote) = in_string {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                in_string = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                in_line_comment = true;
                i += 2;
                continue;
            }
            if bytes[i + 1] == b'*' {
                block_comment_depth = 1;
                i += 2;
                continue;
            }
        }
        if is_rust {
            let r_pos = if b == b'r'
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
            {
                Some(i)
            } else if matches!(b, b'b' | b'c')
                && i + 1 < bytes.len()
                && bytes[i + 1] == b'r'
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
            {
                Some(i + 1)
            } else {
                None
            };
            if let Some(rp) = r_pos {
                let mut k = rp + 1;
                while k < bytes.len() && bytes[k] == b'#' {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b'"' {
                    raw_string_hashes = Some(k - (rp + 1));
                    i = k + 1;
                    continue;
                }
            }
            if b == b'\'' {
                if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                    i += 4;
                    continue;
                }
                if i + 2 < bytes.len()
                    && bytes[i + 1] != b'\\'
                    && bytes[i + 1] != b'\''
                    && bytes[i + 1] != b'\n'
                    && bytes[i + 2] == b'\''
                {
                    i += 3;
                    continue;
                }
            }
        }
        if is_js_ts && b == b'`' {
            in_template = true;
            i += 1;
            continue;
        }
        if b == b'"' || (b == b'\'' && !is_rust) {
            in_string = Some(b);
            i += 1;
            continue;
        }
        if b == b'{' {
            depth += 1;
            saw_open = true;
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
            if let Some(&expr_base) = template_expr_depths.last()
                && depth == expr_base
            {
                template_expr_depths.pop();
                in_template = true;
                i += 1;
                continue;
            }
            if saw_open && depth == 0 {
                return current_line;
            }
        } else if b == b';' && !saw_open && depth == 0 {
            return current_line;
        }
        i += 1;
    }
    fallback_end
}

fn line_byte_offset(source: &str, line_1: usize) -> Option<usize> {
    if line_1 <= 1 {
        return Some(0);
    }
    let mut cur = 1usize;
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            cur += 1;
            if cur == line_1 {
                return Some(idx + 1);
            }
        }
    }
    None
}
