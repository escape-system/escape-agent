//! JSON projections for persistent-PTY terminals and cursors.

use escape_pty::PtyInfo;
use serde_json::{Map, Value, json};

pub(super) fn persistent_info(info: &PtyInfo, session_id: &str) -> Value {
    let mut value = Map::new();
    value.insert("id".to_owned(), json!(info.id));
    value.insert(
        "title".to_owned(),
        json!(info.title.clone().unwrap_or_default()),
    );
    value.insert("command".to_owned(), json!(info.command));
    value.insert("args".to_owned(), json!(info.args));
    value.insert(
        "cwd".to_owned(),
        json!(info.cwd.to_string_lossy().into_owned()),
    );
    value.insert(
        "status".to_owned(),
        json!(if info.running { "running" } else { "exited" }),
    );
    value.insert("pid".to_owned(), json!(info.pid.unwrap_or(0)));
    if let Some(exit) = info.exit.filter(|exit| *exit >= 0) {
        value.insert("exitCode".to_owned(), json!(exit));
    }
    value.insert("sessionID".to_owned(), json!(session_id));
    value.insert("foregroundProcess".to_owned(), Value::Null);
    value.insert(
        "size".to_owned(),
        json!({ "cols": info.cols, "rows": info.rows }),
    );
    value.insert(
        "output".to_owned(),
        json!({ "head": info.output_head, "tail": info.output_bytes }),
    );
    Value::Object(value)
}

/// The wire cursor for the retained text: the position just past the last
/// printable character of the final row. `escape-pty` stores bytes, not cells, so
/// cursor-addressing sequences are not replayed here.
pub(super) fn end_cursor(text: &str, cols: u16, rows: u16) -> Value {
    let cols = u32::from(cols.max(1));
    let rows = u32::from(rows.max(1));
    let lines: Vec<&str> = text.split('\n').collect();
    let y = u32::try_from(lines.len().saturating_sub(1))
        .unwrap_or(u32::MAX)
        .min(rows - 1);
    let width = lines.last().map_or(0, |line| {
        u32::try_from(line.chars().count()).unwrap_or(u32::MAX)
    });
    json!({ "x": width.min(cols - 1), "y": y })
}
