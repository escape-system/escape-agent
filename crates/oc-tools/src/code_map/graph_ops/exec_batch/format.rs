use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;
use tokio::process::Command;

use super::super::super::files::{read_bounded_file, relative_to};
use super::super::super::parsers::parse_symbols;
use super::super::super::ripwire::strip_comments_and_blank_runs;
use super::super::mcp::matches_scope;
use crate::ToolContext;

fn find_symbol_entries(val: &Value) -> Vec<&Value> {
    if let Some(sym) = val.get("symbol").filter(|v| v.is_object()) {
        return vec![sym];
    }
    for key in ["defs", "results", "matches"] {
        if let Some(arr) = val.get(key).and_then(Value::as_array) {
            return arr.iter().collect();
        }
    }
    Vec::new()
}

pub(in super::super) fn extract_handle_from_find_symbol(
    json_text: &str,
    rel_scope: Option<&str>,
) -> Option<String> {
    let val: Value = serde_json::from_str(json_text).ok()?;
    for sym in find_symbol_entries(&val) {
        let Some(file) = sym
            .get("file")
            .or_else(|| sym.get("p"))
            .or_else(|| sym.get("path"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if !matches_scope(file, rel_scope) {
            continue;
        }
        if let Some(handle) = sym.get("handle").and_then(Value::as_str) {
            return Some(handle.to_string());
        }
    }
    None
}

pub(in super::super) fn format_find_symbol_json(
    ctx: &ToolContext,
    root: &Path,
    rel_scope: Option<&str>,
    query: &str,
    json_text: &str,
    limit: usize,
) -> Option<String> {
    let val: Value = serde_json::from_str(json_text).ok()?;
    let entries = find_symbol_entries(&val);
    let mut formatted_rows = Vec::new();
    for sym in entries {
        let Some(rel_file) = sym
            .get("file")
            .or_else(|| sym.get("p"))
            .or_else(|| sym.get("path"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if !matches_scope(rel_file, rel_scope) {
            continue;
        }
        let name = sym.get("name").and_then(Value::as_str).unwrap_or(query);
        let raw_kind = sym.get("kind").and_then(Value::as_str).unwrap_or("symbol");
        let line =
            usize::try_from(sym.get("line").and_then(Value::as_u64).unwrap_or(1)).unwrap_or(1);
        let handle = sym.get("handle").and_then(Value::as_str).unwrap_or("");

        let abs_file = root.join(rel_file);
        let display_rel = relative_to(&ctx.directory, &abs_file);

        let (norm_kind, signature) = resolve_kind_and_signature(&abs_file, name, raw_kind, line);

        let mut row = format!("{display_rel}:{line} [{norm_kind}] {signature}");
        if !handle.is_empty() {
            let _ = write!(row, " | handle={handle}");
        }

        let callers = sym
            .get("calledBy")
            .or_else(|| val.get("calledBy"))
            .and_then(Value::as_array);
        if let Some(callers) = callers
            && !callers.is_empty()
        {
            let names: Vec<&str> = callers
                .iter()
                .take(5)
                .filter_map(|c| c.get("name").and_then(Value::as_str))
                .collect();
            if !names.is_empty() {
                let _ = write!(row, " | callers:[{}]", names.join(","));
            }
        }
        let calls = sym
            .get("calls")
            .or_else(|| val.get("calls"))
            .and_then(Value::as_array);
        if let Some(calls) = calls
            && !calls.is_empty()
        {
            let names: Vec<&str> = calls
                .iter()
                .take(5)
                .filter_map(|c| c.get("name").and_then(Value::as_str))
                .collect();
            if !names.is_empty() {
                let _ = write!(row, " | calls:[{}]", names.join(","));
            }
        }
        formatted_rows.push(row);
        if formatted_rows.len() >= limit {
            break;
        }
    }
    (!formatted_rows.is_empty()).then(|| formatted_rows.join("\n"))
}

fn resolve_kind_and_signature(
    abs_file: &Path,
    name: &str,
    raw_kind: &str,
    line: usize,
) -> (String, String) {
    if let Ok(content) = read_bounded_file(abs_file) {
        let ext = abs_file.extension().and_then(|e| e.to_str()).unwrap_or("");
        let parsed = parse_symbols(&content, ext);
        if let Some(sym) = parsed
            .iter()
            .find(|s| s.name == name && s.line.abs_diff(line) <= 2)
        {
            return (sym.kind.as_str().to_string(), sym.signature.clone());
        }
        if let Some(src_line) = content.lines().nth(line.saturating_sub(1)) {
            let normalized = match raw_kind {
                "iface" => "interface",
                "cls" if src_line.contains("struct ") => "struct",
                "cls" if src_line.contains("enum ") => "enum",
                "cls" if src_line.contains("trait ") => "trait",
                "cls" => "class",
                other => other,
            };
            return (normalized.to_string(), src_line.trim().to_string());
        }
    }
    let normalized = match raw_kind {
        "iface" => "interface",
        "cls" => "class",
        other => other,
    };
    (normalized.to_string(), name.to_string())
}

pub(in super::super) fn format_fetch_body_json(
    ctx: &ToolContext,
    root: &Path,
    json_text: &str,
    compress: bool,
) -> Option<(String, String)> {
    let val: Value = serde_json::from_str(json_text).ok()?;
    let rel_file = val.get("file").and_then(Value::as_str)?;
    let name = val.get("name").and_then(Value::as_str).unwrap_or("symbol");
    let kind = val.get("kind").and_then(Value::as_str).unwrap_or("symbol");
    let def_line = val.get("line").and_then(Value::as_u64).unwrap_or(1);
    let start_off = val.get("start_line").and_then(Value::as_u64).unwrap_or(1);
    let end_off = val
        .get("end_line")
        .and_then(Value::as_u64)
        .unwrap_or(start_off);
    let raw_body = val.get("body").and_then(Value::as_str)?;

    let body = if compress {
        strip_comments_and_blank_runs(raw_body)
    } else {
        raw_body.to_string()
    };

    let abs_file = root.join(rel_file);
    let display_rel = relative_to(&ctx.directory, &abs_file);
    let abs_start = def_line.saturating_add(start_off.saturating_sub(1));
    let abs_end = def_line.saturating_add(end_off.saturating_sub(1));
    let ext = abs_file.extension().and_then(|e| e.to_str()).unwrap_or("");

    let text = format!(
        "Symbol: {name} [{kind}] ({display_rel}:{abs_start}..{abs_end})\n```{ext}\n{body}\n```"
    );
    Some((text, display_rel))
}

pub(in super::super) fn format_uses_xml(
    ctx: &ToolContext,
    root: &Path,
    rel_scope: Option<&str>,
    query: &str,
    xml_text: &str,
) -> Option<(String, usize)> {
    let mut rows = Vec::new();
    let mut rest = xml_text;
    while let Some(pos) = rest.find("<u ") {
        rest = &rest[pos..];
        let Some(end) = rest.find("/>") else {
            break;
        };
        let tag = &rest[..end + 2];
        rest = &rest[end + 2..];

        if let Some(p_val) = extract_xml_attr(tag, "p") {
            let file_only = p_val.rsplit_once(':').map_or(p_val, |(f, _)| f);
            if !matches_scope(file_only, rel_scope) {
                continue;
            }
            let role = extract_xml_attr(tag, "role").unwrap_or("use");
            let in_id = extract_xml_attr(tag, "in_id").unwrap_or("");
            let line_part = p_val.rsplit_once(':').map_or("", |(_, l)| l);
            let display_rel = relative_to(&ctx.directory, &root.join(file_only));
            rows.push(format!(
                "  {display_rel}:{line_part:<4} [{role}] in {in_id}"
            ));
        }
    }

    if rows.is_empty() {
        return None;
    }
    let total = rows.len();
    let out = format!(
        "References to \"{query}\" ({total} hits):\n{}",
        rows.join("\n")
    );
    Some((out, total))
}

pub(in super::super) fn format_grep_json(
    ctx: &ToolContext,
    root: &Path,
    rel_scope: Option<&str>,
    query: &str,
    json_text: &str,
    limit: usize,
) -> Option<(String, usize)> {
    let val: Value = serde_json::from_str(json_text).ok()?;
    let hits = val.get("hits").and_then(Value::as_array)?;
    let mut rows = Vec::new();
    for hit in hits {
        let Some(file) = hit.get("file").and_then(Value::as_str) else {
            continue;
        };
        if !matches_scope(file, rel_scope) {
            continue;
        }
        let line = hit.get("line").and_then(Value::as_u64).unwrap_or(1);
        let in_sym = hit.get("in").and_then(Value::as_str).unwrap_or("");
        let text = hit.get("text").and_then(Value::as_str).unwrap_or("").trim();
        let display_rel = relative_to(&ctx.directory, &root.join(file));
        if in_sym.is_empty() {
            rows.push(format!("  {display_rel}:{line:<4} {text}"));
        } else {
            rows.push(format!("  {display_rel}:{line:<4} [{in_sym}] {text}"));
        }
        if rows.len() >= limit {
            break;
        }
    }
    if rows.is_empty() {
        return None;
    }
    let total = rows.len();
    let out = format!(
        "References to \"{query}\" ({total} hits):\n{}",
        rows.join("\n")
    );
    Some((out, total))
}

pub(in crate::code_map) fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

pub(in super::super) fn truncate_budget(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }
    let mut end = max_chars.max(200);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(nl) = text[..end].rfind('\n')
        && nl > max_chars / 2
    {
        end = nl;
    }
    format!("{}\n<!-- truncated to {max_chars} chars -->", &text[..end])
}

pub(in super::super) async fn detect_git_changed_csv(root: &Path) -> String {
    let mut cmd = Command::new("git");
    crate::code_map::files::harden_git_tokio_command(&mut cmd);
    let Ok(output) = cmd
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain"])
        .output()
        .await
    else {
        return String::new();
    };
    if !output.status.success() {
        return String::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let paths: Vec<String> = stdout
        .lines()
        .filter_map(|line| line.get(3..))
        .map(|p| {
            let trimmed = p.trim();
            trimmed
                .split_once(" -> ")
                .map_or(trimmed, |(_, new_p)| new_p.trim())
                .trim_matches('"')
                .to_string()
        })
        .filter(|p| !p.is_empty())
        .collect();
    paths.join(",")
}
