//! Text normalization and untitled-session detection helpers for auto-titling.

use serde_json::Value;

pub(super) const MAX_TITLE_CHARS: usize = 100;

/// Match `None`, empty, `"New session"`, `"Child session"`, or upstream default
/// `"New session - <ISO>"` / `"Child session - <ISO>"`.
#[must_use]
pub(in crate::turn) fn is_untitled(title: Option<&str>) -> bool {
    let Some(raw) = title.map(str::trim) else {
        return true;
    };
    if raw.is_empty()
        || raw.eq_ignore_ascii_case("New session")
        || raw.eq_ignore_ascii_case("Child session")
    {
        return true;
    }
    let rest = raw
        .strip_prefix("New session - ")
        .or_else(|| raw.strip_prefix("Child session - "));
    let Some(ts) = rest else {
        return false;
    };
    // Match ISO-8601 UTC millisecond stamps like `2026-11-25T19:43:42.123Z`.
    let b = ts.as_bytes();
    b.len() == 24
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'.'
        && b[23] == b'Z'
}

pub(super) fn assistant_row_text(row: &Value) -> Option<String> {
    let parts = row
        .get("content")
        .or_else(|| row.get("parts"))
        .and_then(Value::as_array)?;
    let mut combined = String::new();
    for part in parts {
        if part.get("type").and_then(Value::as_str) == Some("text")
            && let Some(text) = part.get("text").and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(text.trim());
        }
    }
    (!combined.is_empty()).then_some(combined)
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut end = text.len();
    for (count, (idx, _)) in text.char_indices().enumerate() {
        if count == max_chars {
            end = idx;
            break;
        }
    }
    text[..end].to_owned()
}

fn strip_think_blocks(raw: &str) -> String {
    let mut out = raw.to_owned();
    while let Some(start) = out.find("<think>") {
        if let Some(rel_end) = out[start..].find("</think>") {
            let end = start + rel_end + "</think>".len();
            out.replace_range(start..end, "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

pub(in crate::turn) fn normalize_title(raw: &str) -> Option<String> {
    let cleaned = strip_think_blocks(raw);
    let line = cleaned
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let mut text = line;
    if let Some(rest) = text
        .strip_prefix("Title:")
        .or_else(|| text.strip_prefix("title:"))
    {
        text = rest.trim();
    }
    for quote in ['"', '\'', '`'] {
        if text.len() >= 2 && text.starts_with(quote) && text.ends_with(quote) {
            text = text[1..text.len() - 1].trim();
        }
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_end_matches('.').trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= MAX_TITLE_CHARS {
        return Some(trimmed.to_owned());
    }
    let prefix = truncate_chars(trimmed, MAX_TITLE_CHARS - 3);
    Some(format!("{}...", prefix.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_untitled_recognizes_empty_and_default_titles() {
        assert!(is_untitled(None));
        assert!(is_untitled(Some("")));
        assert!(is_untitled(Some("   ")));
        assert!(is_untitled(Some("New session")));
        assert!(is_untitled(Some("Child session")));
        assert!(is_untitled(Some("New session - 2026-11-25T19:43:42.123Z")));
        assert!(is_untitled(Some(
            "Child session - 2026-11-25T19:43:42.123Z"
        )));
        assert!(!is_untitled(Some("Fix auth token refresh")));
        assert!(!is_untitled(Some("runtime test")));
    }

    #[test]
    fn normalize_title_strips_thinking_quotes_prefix_and_truncates() {
        assert_eq!(
            normalize_title("<think>reasoning</think>\nTitle: \"Fix `auth.rs` timeout.\""),
            Some("Fix `auth.rs` timeout".to_owned())
        );
        let long = "a".repeat(120);
        let normalized = normalize_title(&long).expect("non-empty");
        assert_eq!(normalized.chars().count(), MAX_TITLE_CHARS);
        assert!(normalized.ends_with("..."));
    }
}
