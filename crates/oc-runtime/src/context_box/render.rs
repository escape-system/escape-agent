use std::fmt::Write as _;

use serde_json::{Map, Value};

/// Render the cache-stable `<boxes root="...">` index for in-session (`tree`
/// and `session`) boxes. Content is never included: the model reads it through
/// `box_read` when it needs it.
#[must_use]
pub fn render_box_index(root_id: &str, boxes: &[Value], limit: usize) -> String {
    let header = format!("<boxes root=\"{}\">", escape_attr(root_id));
    render_index_block(&header, boxes, limit, false)
}

/// Render the initial-epoch `<boxes scope="project" project="...">` index for
/// cross-session project boxes. Only box keys, character sizes, and descriptions
/// are rendered so the model decides whether to read a box via `box_read`.
#[must_use]
pub fn render_project_box_index(project_id: &str, boxes: &[Value], limit: usize) -> String {
    let header = format!(
        "<boxes scope=\"project\" project=\"{}\">",
        escape_attr(project_id)
    );
    render_index_block(&header, boxes, limit, true)
}

fn render_index_block(header: &str, boxes: &[Value], limit: usize, project_only: bool) -> String {
    let mut live: Vec<&Value> = boxes
        .iter()
        .filter(|value| value.get("timeExpired").is_none())
        .filter(|value| {
            let is_project = value.get("scope").and_then(Value::as_str) == Some("project");
            is_project == project_only
        })
        .collect();
    if live.is_empty() {
        return String::new();
    }
    live.sort_by(|left, right| {
        left.get("key")
            .and_then(Value::as_str)
            .cmp(&right.get("key").and_then(Value::as_str))
    });
    let mut out = String::with_capacity(128 + live.len() * 64);
    let _ = writeln!(out, "{header}");
    for (index, value) in live.iter().enumerate() {
        if index >= limit {
            // The caller fetches one row past `limit`, so the extra row proves
            // more exist; the true total may be higher.
            let _ = writeln!(
                out,
                "- … {} more boxes; call box_list",
                live.len().saturating_sub(limit)
            );
            break;
        }
        let key = value.get("key").and_then(Value::as_str).unwrap_or_default();
        let kind = value
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("stable");
        let scope = value.get("scope").and_then(Value::as_str).unwrap_or("tree");
        let badge = box_badge(scope, kind);
        let size = value.get("size").and_then(Value::as_u64).unwrap_or(0);
        let note = value
            .get("description")
            .or_else(|| value.get("title"))
            .and_then(Value::as_str)
            .map(one_line)
            .filter(|note| !note.is_empty());
        match note {
            Some(note) => {
                let _ = writeln!(out, "- {badge} {key} ({size} chars) — {note}");
            }
            None => {
                let _ = writeln!(out, "- {badge} {key} ({size} chars)");
            }
        }
    }
    out.push_str("</boxes>");
    out
}

pub(super) fn box_badge(scope: &str, kind: &str) -> String {
    match scope {
        "session" => format!("[{kind}, session]"),
        "project" => "[project]".to_owned(),
        _ => format!("[{kind}]"),
    }
}

/// One-line, length-bounded description for the index.
pub(super) fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(160).collect()
}

fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Content-free projection of one store box row, used for every tool metadata
/// payload. A box body is returned only by `box_read`'s `output`; metadata is
/// attached to events and transcripts, so it must never carry the body.
///
/// Fields: `id`, `key`, `kind`, `title`, `description` (omitted when absent),
/// `size`, `revision`, `timeCreated`, `timeUpdated`, `rootID`, `ownerSession`
/// and `tags` verbatim. `content` and `timeExpired` are intentionally absent.
pub(super) fn box_summary(value: &Value) -> Value {
    const FIELDS: [&str; 13] = [
        "id",
        "key",
        "scope",
        "kind",
        "title",
        "description",
        "size",
        "revision",
        "timeCreated",
        "timeUpdated",
        "projectID",
        "rootID",
        "ownerSession",
    ];
    let mut map = Map::new();
    for field in FIELDS {
        if let Some(field_value) = value.get(field) {
            map.insert(field.to_owned(), field_value.clone());
        }
    }
    if let Some(tags) = value.get("tags") {
        map.insert("tags".to_owned(), tags.clone());
    }
    Value::Object(map)
}
