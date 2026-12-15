use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::super::files::relative_to;
use super::{SemanticPrecisionOracle, SemanticRequest};
use crate::ToolContext;

pub(super) async fn query_lsp_for_op(
    oracle: &dyn SemanticPrecisionOracle,
    base: &Path,
    operation: &str,
    file_str: &str,
    line: u32,
    character: u32,
) -> BTreeSet<String> {
    let mut rows = BTreeSet::new();
    match operation {
        "lego" => {
            if let Ok(val) = oracle
                .query(SemanticRequest::Implementations {
                    file_path: file_str.to_string(),
                    line,
                    character,
                })
                .await
            {
                for row in extract_lsp_locations(base, &val, 25) {
                    rows.insert(format!("[LSP impl] {row}"));
                }
            }
        }
        "references" => {
            if let Ok(val) = oracle
                .query(SemanticRequest::References {
                    file_path: file_str.to_string(),
                    line,
                    character,
                })
                .await
            {
                for row in extract_lsp_locations(base, &val, 25) {
                    rows.insert(format!("[LSP ref] {row}"));
                }
            }
        }
        "impact" => {
            if let Ok(val) = oracle
                .query(SemanticRequest::IncomingCalls {
                    file_path: file_str.to_string(),
                    line,
                    character,
                })
                .await
            {
                for row in extract_call_hierarchy_rows(base, "caller", &val, 20) {
                    rows.insert(row);
                }
            }
            if rows.is_empty()
                && let Ok(val) = oracle
                    .query(SemanticRequest::References {
                        file_path: file_str.to_string(),
                        line,
                        character,
                    })
                    .await
            {
                for row in extract_lsp_locations(base, &val, 20) {
                    rows.insert(format!("[LSP ref] {row}"));
                }
            }
        }
        _ => {
            if let Ok(val) = oracle
                .query(SemanticRequest::Definition {
                    file_path: file_str.to_string(),
                    line,
                    character,
                })
                .await
            {
                for row in extract_lsp_locations(base, &val, 5) {
                    rows.insert(format!("[LSP def] {row}"));
                }
            }
            if let Ok(val) = oracle
                .query(SemanticRequest::IncomingCalls {
                    file_path: file_str.to_string(),
                    line,
                    character,
                })
                .await
            {
                for row in extract_call_hierarchy_rows(base, "caller", &val, 10) {
                    rows.insert(row);
                }
            }
            if let Ok(val) = oracle
                .query(SemanticRequest::OutgoingCalls {
                    file_path: file_str.to_string(),
                    line,
                    character,
                })
                .await
            {
                for row in extract_call_hierarchy_rows(base, "callee", &val, 10) {
                    rows.insert(row);
                }
            }
        }
    }
    rows
}

pub(super) async fn append_lsp_diagnostics(
    oracle: &dyn SemanticPrecisionOracle,
    rel: &str,
    file_str: &str,
    fallback_line: u32,
    rows: &mut BTreeSet<String>,
) {
    if let Ok(diag_val) = oracle
        .query(SemanticRequest::Diagnostics {
            file_path: file_str.to_string(),
        })
        .await
        && let Some(items) = diag_val.as_array()
    {
        for item in items.iter().take(5) {
            if item.get("severity").and_then(Value::as_i64) == Some(1)
                && let Some(msg) = item.get("message").and_then(Value::as_str)
            {
                let dline = item
                    .pointer("/range/start/line")
                    .and_then(Value::as_u64)
                    .map_or(fallback_line, |l| u32::try_from(l + 1).unwrap_or(u32::MAX));
                rows.insert(format!("[LSP error] {rel}:{dline} {}", msg.trim()));
            }
        }
    }
}

pub(super) fn resolve_file_line_anchor(
    ctx: &ToolContext,
    target_path: &Path,
    query: &str,
) -> Option<(PathBuf, u32, u32)> {
    let token = query
        .split_whitespace()
        .find(|w| w.contains(':'))?
        .trim_start_matches('@')
        .trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '`'));
    let (file_raw, line_raw) = token.rsplit_once(':')?;
    let line_1 = line_raw.parse::<u32>().ok()?;
    let base = if target_path.is_dir() {
        target_path
    } else {
        target_path.parent().unwrap_or(&ctx.directory)
    };
    let abs = [base.join(file_raw), ctx.directory.join(file_raw)]
        .into_iter()
        .find(|p| p.is_file())?;
    Some((abs, line_1.max(1), 1))
}

pub(super) fn extract_lsp_locations(base: &Path, val: &Value, cap: usize) -> Vec<String> {
    let mut out = Vec::new();
    let arr = if let Some(items) = val.as_array() {
        items.as_slice()
    } else if let Some(items) = val.get("symbols").and_then(Value::as_array) {
        items.as_slice()
    } else {
        std::slice::from_ref(val)
    };
    for item in arr {
        if out.len() >= cap {
            break;
        }
        let loc = item.get("location").unwrap_or(item);
        let uri = loc
            .get("uri")
            .or_else(|| loc.get("targetUri"))
            .and_then(Value::as_str);
        let range = loc
            .get("range")
            .or_else(|| loc.get("targetSelectionRange"))
            .or_else(|| loc.get("targetRange"));
        let Some(uri_str) = uri else {
            continue;
        };
        let path_str = uri_to_display_path(base, uri_str);
        let line = range
            .and_then(|r| r.pointer("/start/line"))
            .and_then(Value::as_u64)
            .map_or(1, |l| l.saturating_add(1));
        let label = item
            .get("name")
            .and_then(Value::as_str)
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        out.push(format!("{path_str}:{line}{label}"));
    }
    out
}

fn extract_call_hierarchy_rows(base: &Path, role: &str, val: &Value, cap: usize) -> Vec<String> {
    let Some(items) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in items.iter().take(cap) {
        let node = entry
            .get("from")
            .or_else(|| entry.get("to"))
            .unwrap_or(entry);
        let name = node.get("name").and_then(Value::as_str).unwrap_or("symbol");
        let uri = node.get("uri").and_then(Value::as_str).unwrap_or("");
        let line = node
            .pointer("/selectionRange/start/line")
            .or_else(|| node.pointer("/range/start/line"))
            .and_then(Value::as_u64)
            .map_or(1, |l| l.saturating_add(1));
        let path_str = if uri.is_empty() {
            String::new()
        } else {
            format!(" ({}:{line})", uri_to_display_path(base, uri))
        };
        out.push(format!("[LSP {role}] {name}{path_str}"));
    }
    out
}

fn uri_to_display_path(base: &Path, uri: &str) -> String {
    let raw = uri.strip_prefix("file://").unwrap_or(uri);
    let decoded = percent_decode(raw);
    relative_to(base, Path::new(&decoded))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolve_file_line_anchor_returns_one_based_line_and_col() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("sample.rs");
        std::fs::write(&file, "fn one() {}\nfn two() {}\n").expect("write");
        let ctx = ToolContext {
            session_id: "ses_test".to_owned(),
            directory: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            cancel: None,
            whole_read: false,
        };
        let (abs, line, col) =
            resolve_file_line_anchor(&ctx, dir.path(), "@sample.rs:2").expect("anchor");
        assert_eq!(abs, file);
        assert_eq!((line, col), (2, 1));

        let (_, clamped_line, clamped_col) =
            resolve_file_line_anchor(&ctx, &file, "sample.rs:0").expect("clamped");
        assert_eq!((clamped_line, clamped_col), (1, 1));
    }
}
