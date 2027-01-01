use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::Store;
use crate::error::StoreError;

const MAX_FTS_BODY_BYTES: usize = 32 * 1024;
const SLIM_EVENT_TYPES: &[&str] = &["session.tool.success.2", "session.reasoning.ended.1"];

/// Byte count and row count for one stored event type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventTypeStat {
    pub event_type: String,
    pub count: u64,
    pub bytes: u64,
}

/// Snapshot of SQLite storage health and payload footprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbStats {
    pub path: String,
    pub sqlite_version: String,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub shm_bytes: u64,
    pub page_size: u64,
    pub page_count: u64,
    pub freelist_count: u64,
    pub session_count: u64,
    pub message_count: u64,
    pub event_count: u64,
    pub fts_count: u64,
    pub message_payload_bytes: u64,
    pub event_payload_bytes: u64,
    pub top_event_types: Vec<EventTypeStat>,
}

/// Controls [`Store::slim_redundant_events`].
#[derive(Debug, Clone, Copy)]
pub struct SlimOptions {
    /// Only slim events whose JSON payload is at least this many bytes.
    pub min_bytes: usize,
    /// When `false`, compute exact savings without modifying any rows.
    pub apply: bool,
    /// When `true`, skip aggregates whose session is not currently idle.
    pub only_idle: bool,
}

impl Default for SlimOptions {
    fn default() -> Self {
        Self {
            min_bytes: 4_096,
            apply: false,
            only_idle: true,
        }
    }
}

/// Outcome of a redundant-event slimming pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlimReport {
    pub applied: bool,
    pub candidates: usize,
    pub slimmed: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub saved_bytes: u64,
}

/// Outcome of rebuilding `session_message_fts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexReport {
    pub indexed: usize,
    pub skipped: usize,
}

/// One ranked hit from [`Store::search_messages_fts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSearchHit {
    pub session_id: String,
    pub message_id: String,
    pub snippet: String,
}

/// Inspects a SQLite database file strictly read-only without taking `<db>.lock`.
pub fn inspect_db_file(path: &Path) -> Result<DbStats, StoreError> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    collect_stats(&connection, path)
}

fn sidecar_len(path: &Path, suffix: &str) -> u64 {
    let mut raw = path.as_os_str().to_owned();
    raw.push(suffix);
    std::fs::metadata(raw).map_or(0, |meta| meta.len())
}

fn row_u64(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    let raw: i64 = row.get(idx)?;
    Ok(u64::try_from(raw).unwrap_or(0))
}

fn collect_stats(connection: &Connection, path: &Path) -> Result<DbStats, StoreError> {
    let sqlite_version: String =
        connection.query_row("SELECT sqlite_version()", [], |row| row.get(0))?;
    let page_size = connection.query_row("PRAGMA page_size", [], |row| row_u64(row, 0))?;
    let page_count = connection.query_row("PRAGMA page_count", [], |row| row_u64(row, 0))?;
    let freelist_count =
        connection.query_row("PRAGMA freelist_count", [], |row| row_u64(row, 0))?;

    let table_exists = |name: &str| -> Result<bool, StoreError> {
        let count: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table','view') AND name = ?1",
            [name],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    };
    let count_table = |name: &str| -> Result<u64, StoreError> {
        if !table_exists(name)? {
            return Ok(0);
        }
        let sql = format!("SELECT COUNT(*) FROM {name}");
        Ok(connection.query_row(&sql, [], |row| row_u64(row, 0))?)
    };

    let session_count = count_table("session_v2")?;
    let message_count = count_table("session_message")?;
    let event_count = count_table("event")?;
    let fts_count = count_table("session_message_fts")?;

    let message_payload_bytes = if table_exists("session_message")? {
        connection.query_row(
            "SELECT COALESCE(SUM(LENGTH(CAST(data AS BLOB))), 0) FROM session_message",
            [],
            |row| row_u64(row, 0),
        )?
    } else {
        0
    };
    let event_payload_bytes = if table_exists("event")? {
        connection.query_row(
            "SELECT COALESCE(SUM(LENGTH(CAST(data AS BLOB))), 0) FROM event",
            [],
            |row| row_u64(row, 0),
        )?
    } else {
        0
    };

    let mut top_event_types = Vec::new();
    if table_exists("event")? {
        let mut stmt = connection.prepare(
            "SELECT type, COUNT(*), COALESCE(SUM(LENGTH(CAST(data AS BLOB))), 0) AS b
             FROM event GROUP BY type ORDER BY b DESC LIMIT 10",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            top_event_types.push(EventTypeStat {
                event_type: row.get(0)?,
                count: row_u64(row, 1)?,
                bytes: row_u64(row, 2)?,
            });
        }
    }

    let db_bytes =
        std::fs::metadata(path).map_or(page_count.saturating_mul(page_size), |m| m.len());
    Ok(DbStats {
        path: path.to_string_lossy().into_owned(),
        sqlite_version,
        db_bytes,
        wal_bytes: sidecar_len(path, "-wal"),
        shm_bytes: sidecar_len(path, "-shm"),
        page_size,
        page_count,
        freelist_count,
        session_count,
        message_count,
        event_count,
        fts_count,
        message_payload_bytes,
        event_payload_bytes,
        top_event_types,
    })
}

/// Extracts concise human-searchable text from a wire message payload,
/// omitting base64 blobs, patch diffs, and tool metadata noise.
pub(crate) fn extract_fts_body(data: &Value) -> String {
    let mut out = String::new();
    let push_chunk = |out: &mut String, text: &str| {
        let trimmed = text.trim();
        if trimmed.is_empty() || out.len() >= MAX_FTS_BODY_BYTES {
            return;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let remaining = MAX_FTS_BODY_BYTES - out.len();
        if trimmed.len() <= remaining {
            out.push_str(trimmed);
        } else {
            let mut end = remaining;
            while end > 0 && !trimmed.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&trimmed[..end]);
        }
    };

    if let Some(text) = data.get("text").and_then(Value::as_str) {
        push_chunk(&mut out, text);
    }
    if let Some(desc) = data.get("description").and_then(Value::as_str) {
        push_chunk(&mut out, desc);
    }
    if let Some(summary) = data.get("summary").and_then(Value::as_str) {
        push_chunk(&mut out, summary);
    }
    if let Some(parts) = data.get("content").and_then(Value::as_array) {
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("text" | "reasoning") => {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        push_chunk(&mut out, text);
                    }
                }
                Some("tool") => {
                    if let Some(name) = part.get("name").and_then(Value::as_str) {
                        push_chunk(&mut out, name);
                    }
                    if let Some(path) = part
                        .get("state")
                        .and_then(|s| s.get("input"))
                        .and_then(|i| i.get("path"))
                        .and_then(Value::as_str)
                    {
                        push_chunk(&mut out, path);
                    }
                    if let Some(cmd) = part
                        .get("state")
                        .and_then(|s| s.get("input"))
                        .and_then(|i| i.get("command"))
                        .and_then(Value::as_str)
                    {
                        push_chunk(&mut out, cmd);
                    }
                    if let Some(items) = part
                        .get("state")
                        .and_then(|s| s.get("content"))
                        .and_then(Value::as_array)
                    {
                        for item in items {
                            if item.get("type").and_then(Value::as_str) == Some("text")
                                && let Some(text) = item.get("text").and_then(Value::as_str)
                                && !text.starts_with("data:")
                            {
                                push_chunk(&mut out, text);
                            }
                        }
                    }
                }
                _ => {}
            }
            if out.len() >= MAX_FTS_BODY_BYTES {
                break;
            }
        }
    }
    out
}

pub(crate) fn upsert_message_fts_body(
    transaction: &rusqlite::Transaction<'_>,
    session_id: &str,
    message_id: &str,
    body: &str,
) -> Result<(), StoreError> {
    let existing: Option<i64> = transaction
        .query_row(
            "SELECT fts_rowid FROM session_message_fts_map
             WHERE session_id = ?1 AND message_id = ?2",
            params![session_id, message_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(fts_rowid) = existing {
        transaction.execute(
            "DELETE FROM session_message_fts WHERE rowid = ?1",
            params![fts_rowid],
        )?;
        transaction.execute(
            "DELETE FROM session_message_fts_map
             WHERE session_id = ?1 AND message_id = ?2",
            params![session_id, message_id],
        )?;
    }
    if !body.is_empty() {
        transaction.execute(
            "INSERT INTO session_message_fts (session_id, message_id, body) VALUES (?1, ?2, ?3)",
            params![session_id, message_id, body],
        )?;
        let fts_rowid = transaction.last_insert_rowid();
        transaction.execute(
            "INSERT OR REPLACE INTO session_message_fts_map (session_id, message_id, fts_rowid)
             VALUES (?1, ?2, ?3)",
            params![session_id, message_id, fts_rowid],
        )?;
    }
    Ok(())
}

fn slim_event_payload(event_type: &str, raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let original_bytes = raw.len();
    match event_type {
        "session.tool.success.2" => {
            if value
                .get("metadata")
                .and_then(|m| m.get("slimmed"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return None;
            }
            let obj = value.as_object()?;
            let session_id = obj.get("sessionID")?.clone();
            let assistant_message_id = obj.get("assistantMessageID")?.clone();
            let id = obj.get("id")?.clone();
            let executed = obj.get("executed")?.clone();
            let slim = json!({
                "sessionID": session_id,
                "assistantMessageID": assistant_message_id,
                "id": id,
                "executed": executed,
                "content": [{
                    "type": "text",
                    "text": format!("[slimmed event payload: {original_bytes} bytes; see session_message]")
                }],
                "metadata": {
                    "slimmed": true,
                    "originalBytes": original_bytes
                }
            });
            serde_json::to_string(&slim).ok()
        }
        "session.reasoning.ended.1" => {
            if value
                .get("native")
                .and_then(|m| m.get("slimmed"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return None;
            }
            let obj = value.as_object()?;
            let session_id = obj.get("sessionID")?.clone();
            let assistant_message_id = obj.get("assistantMessageID")?.clone();
            let ordinal = obj.get("ordinal")?.clone();
            let slim = json!({
                "sessionID": session_id,
                "assistantMessageID": assistant_message_id,
                "ordinal": ordinal,
                "text": format!("[slimmed reasoning payload: {original_bytes} bytes; see session_message]"),
                "native": {
                    "slimmed": true,
                    "originalBytes": original_bytes
                }
            });
            serde_json::to_string(&slim).ok()
        }
        _ => None,
    }
}

fn sanitize_fts_query(raw: &str) -> String {
    let terms: Vec<String> = raw
        .split_whitespace()
        .filter_map(|token| {
            let cleaned: String = token
                .chars()
                .filter(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{cleaned}\"*"))
            }
        })
        .collect();
    terms.join(" ")
}
