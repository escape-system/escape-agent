//! Diagnostics formatting and cursor identifier extraction.

use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;

use crate::error::LspError;
use crate::supervisor::LspSupervisor;

use super::ERROR_TEXT_LIMIT;

/// Diagnostics produced after an edit, ready for the tool result.
#[derive(Debug, Clone)]
pub struct EditDiagnostics {
    /// Severity-1 error text to append to the model output, when any.
    pub text: Option<String>,
    /// Full diagnostics JSON for `metadata.diagnostics`.
    pub metadata: Value,
}

/// Cached diagnostics for `path` as a JSON array (`lsp_diagnostics`).
pub async fn diagnostics(supervisor: &LspSupervisor, path: &Path) -> Result<Value, LspError> {
    Ok(supervisor.diagnostics_json(path).await)
}

/// Wait for diagnostics after an edit and prepare the model text/metadata.
pub async fn edit_diagnostics(
    supervisor: &LspSupervisor,
    path: &Path,
) -> Result<Option<EditDiagnostics>, LspError> {
    let Some(cached) = supervisor.touch_and_wait(path).await? else {
        return Ok(None);
    };
    let merged = cached.merged();
    if merged.is_empty() {
        return Ok(None);
    }
    Ok(Some(EditDiagnostics {
        text: format_errors(path, &merged),
        metadata: Value::Array(merged),
    }))
}

/// Render severity-1 diagnostics in the documented tool-output shape.
#[must_use]
pub fn format_errors(path: &Path, diagnostics: &[Value]) -> Option<String> {
    let errors: Vec<&Value> = diagnostics
        .iter()
        .filter(|item| item.get("severity").and_then(Value::as_i64) == Some(1))
        .take(ERROR_TEXT_LIMIT)
        .collect();
    if errors.is_empty() {
        return None;
    }
    let mut text = String::from("LSP errors detected in this file:\n");
    let _ = writeln!(text, "<diagnostics file=\"{}\">", path.display());
    for error in errors {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("(no diagnostic message)");
        if let Some(range) = error.get("range") {
            let line = range
                .pointer("/start/line")
                .and_then(Value::as_u64)
                .map_or(1, |l| l.saturating_add(1));
            let character = range
                .pointer("/start/character")
                .and_then(Value::as_u64)
                .map_or(1, |c| c.saturating_add(1));
            let _ = writeln!(text, "ERROR [{line}:{character}] {message}");
        } else {
            let _ = writeln!(text, "ERROR {message}");
        }
    }
    text.push_str("</diagnostics>");
    Some(text)
}

pub(super) fn identifier_at(text: &str, offset: usize) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let mut offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let mut start = offset;
    while start > 0 {
        let Some(previous) = text[..start].chars().next_back() else {
            break;
        };
        if is_identifier_char(previous) {
            start -= previous.len_utf8();
        } else {
            break;
        }
    }
    let mut end = offset;
    while end < text.len() {
        let Some(next) = text[end..].chars().next() else {
            break;
        };
        if is_identifier_char(next) {
            end += next.len_utf8();
        } else {
            break;
        }
    }
    (start < end).then(|| text[start..end].to_owned())
}

fn is_identifier_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}
