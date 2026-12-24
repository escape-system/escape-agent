//! Database diagnostics, safe maintenance, event slimming, and FTS5 message search.
//!
//! `inspect_db_file` opens the database read-only without acquiring `<db>.lock`,
//! so operators can inspect a live server safely. Mutating operations run
//! through [`Store`] (which holds the writer thread and `<db>.lock`).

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

impl Store {
    /// Collects storage statistics from the read pool.
    pub async fn doctor(&self) -> Result<DbStats, StoreError> {
        let path = self
            .path()
            .map_or_else(|| std::path::PathBuf::from(":memory:"), Path::to_path_buf);
        self.read(move |connection| collect_stats(connection, &path))
            .await
    }

    /// Runs `PRAGMA wal_checkpoint(TRUNCATE)` and returns `(busy, log, checkpointed)`.
    pub async fn checkpoint(&self) -> Result<(i64, i64, i64), StoreError> {
        self.write(|connection| {
            let row = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            Ok(row)
        })
        .await
    }

    /// Reclaims freelist pages and refreshes SQLite planner statistics.
    pub async fn vacuum(&self) -> Result<(), StoreError> {
        self.write(|connection| {
            connection.execute_batch("VACUUM; PRAGMA optimize;")?;
            Ok(())
        })
        .await
    }

    /// Reads the current SQLite `PRAGMA user_version` (schema generation).
    pub async fn user_version(&self) -> Result<i64, StoreError> {
        self.read(|connection| {
            let version = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            Ok(version)
        })
        .await
    }

    /// Writes a consistent online backup using `VACUUM INTO` and returns the
    /// source database's `PRAGMA user_version`. Safe against live WAL activity.
    pub async fn backup_into(&self, dest: &Path) -> Result<i64, StoreError> {
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let target = dest.to_string_lossy().replace('\'', "''");
        self.write(move |connection| {
            let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            connection.execute_batch(&format!("VACUUM INTO '{target}';"))?;
            Ok(version)
        })
        .await
    }

    /// Slims oversized redundant `session.tool.success.2` and
    /// `session.reasoning.ended.1` rows in `event` while keeping typed wire
    /// fields valid and leaving `session_message` untouched.
    pub async fn slim_redundant_events(&self, opts: SlimOptions) -> Result<SlimReport, StoreError> {
        let min_bytes = i64::try_from(opts.min_bytes).unwrap_or(i64::MAX);
        if !opts.apply {
            return self
                .read(move |connection| scan_slim_candidates(connection, opts, min_bytes, false))
                .await
                .map(|(report, _)| report);
        }
        self.write(move |connection| {
            let (mut report, updates) = scan_slim_candidates(connection, opts, min_bytes, true)?;
            report.slimmed = updates.len();
            if !updates.is_empty() {
                let tx = connection.transaction()?;
                {
                    let mut upd = tx.prepare("UPDATE event SET data = ?1 WHERE id = ?2")?;
                    for (id, slim) in &updates {
                        upd.execute(params![slim, id])?;
                    }
                }
                tx.commit()?;
            }
            Ok(report)
        })
        .await
    }

    /// Rebuilds `session_message_fts` from `session_message` without storing
    /// diff patches or binary blobs.
    pub async fn reindex_message_fts(&self) -> Result<ReindexReport, StoreError> {
        self.write(|connection| {
            let tx = connection.transaction()?;
            tx.execute("DELETE FROM session_message_fts", [])?;
            tx.execute("DELETE FROM session_message_fts_map", [])?;
            let mut indexed = 0usize;
            let mut skipped = 0usize;
            {
                let mut read = tx.prepare("SELECT session_id, id, data FROM session_message")?;
                let mut insert = tx.prepare(
                    "INSERT INTO session_message_fts (session_id, message_id, body)
                     VALUES (?1, ?2, ?3)",
                )?;
                let mut insert_map = tx.prepare(
                    "INSERT OR REPLACE INTO session_message_fts_map
                        (session_id, message_id, fts_rowid)
                     VALUES (?1, ?2, ?3)",
                )?;
                let mut rows = read.query([])?;
                while let Some(row) = rows.next()? {
                    let session_id: String = row.get(0)?;
                    let message_id: String = row.get(1)?;
                    let raw: String = row.get(2)?;
                    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
                        skipped += 1;
                        continue;
                    };
                    let body = extract_fts_body(&data);
                    if body.is_empty() {
                        skipped += 1;
                        continue;
                    }
                    insert.execute(params![&session_id, &message_id, &body])?;
                    let fts_rowid = tx.last_insert_rowid();
                    insert_map.execute(params![&session_id, &message_id, fts_rowid])?;
                    indexed += 1;
                }
            }
            tx.commit()?;
            Ok(ReindexReport { indexed, skipped })
        })
        .await
    }

    /// Performs ranked full-text message search across all sessions using FTS5.
    pub async fn search_messages_fts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MessageSearchHit>, StoreError> {
        let fts_query = sanitize_fts_query(query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 100);
        self.read(move |connection| {
            let mut stmt = connection.prepare(
                "SELECT session_id, message_id, snippet(session_message_fts, 2, '', '', ' … ', 24)
                 FROM session_message_fts
                 WHERE session_message_fts MATCH ?1
                 ORDER BY bm25(session_message_fts)
                 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![&fts_query, i64::try_from(limit).unwrap_or(20)])?;
            let mut hits = Vec::new();
            while let Some(row) = rows.next()? {
                hits.push(MessageSearchHit {
                    session_id: row.get(0)?,
                    message_id: row.get(1)?,
                    snippet: row.get(2)?,
                });
            }
            Ok(hits)
        })
        .await
    }
}

fn scan_slim_candidates(
    connection: &Connection,
    opts: SlimOptions,
    min_bytes: i64,
    collect_updates: bool,
) -> Result<(SlimReport, Vec<(String, String)>), StoreError> {
    let sql = if opts.only_idle {
        "SELECT e.id, e.type, e.data
         FROM event e
         LEFT JOIN session_v2 s ON s.id = e.aggregate_id
         WHERE e.type IN (?1, ?2)
           AND LENGTH(CAST(e.data AS BLOB)) >= ?3
           AND (s.id IS NULL OR s.time_idle IS NOT NULL)"
    } else {
        "SELECT e.id, e.type, e.data
         FROM event e
         WHERE e.type IN (?1, ?2)
           AND LENGTH(CAST(e.data AS BLOB)) >= ?3"
    };
    let mut updates: Vec<(String, String)> = Vec::new();
    let mut bytes_before = 0u64;
    let mut bytes_after = 0u64;
    let mut candidates = 0usize;
    let mut stmt = connection.prepare(sql)?;
    let mut rows = stmt.query(params![SLIM_EVENT_TYPES[0], SLIM_EVENT_TYPES[1], min_bytes])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let event_type: String = row.get(1)?;
        let raw: String = row.get(2)?;
        let Some(slim) = slim_event_payload(&event_type, &raw) else {
            continue;
        };
        if slim.len() >= raw.len() {
            continue;
        }
        candidates += 1;
        bytes_before = bytes_before.saturating_add(raw.len() as u64);
        bytes_after = bytes_after.saturating_add(slim.len() as u64);
        if collect_updates {
            updates.push((id, slim));
        }
    }
    Ok((
        SlimReport {
            applied: opts.apply,
            candidates,
            slimmed: 0,
            bytes_before,
            bytes_after,
            saved_bytes: bytes_before.saturating_sub(bytes_after),
        },
        updates,
    ))
}

/// Reads `PRAGMA user_version` from a database file on disk without running
/// migrations (used by the self-update watchdog to restore DB backups only
/// when a failed release actually altered schema version or corrupted the DB).
pub fn peek_user_version(path: &Path) -> Result<i64, StoreError> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(2_000));
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewEvent, NewMessage, NewSession};
    use escape_types::payload::{SessionReasoningEnded, SessionToolSuccess};

    #[tokio::test]
    async fn slim_redundant_events_preserves_typed_shapes_and_respects_dry_run() {
        let store = Store::open_memory().await.unwrap();
        store
            .create_session(NewSession {
                id: "ses_slim".to_owned(),
                parent_id: None,
                project_id: "prj_1".to_owned(),
                directory: "/tmp".to_owned(),
                title: Some("slim".to_owned()),
                agent: None,
                model: None,
                metadata: None,
                permissions: None,
                time_created: 1,
            })
            .await
            .unwrap();
        store
            .mark_session_idle("ses_slim", 2, "completed")
            .await
            .unwrap();

        let big_output = "line of output\n".repeat(400);
        store
            .append_event(NewEvent {
                id: "evt_tool_big".to_owned(),
                aggregate_id: "ses_slim".to_owned(),
                kind: "session.tool.success".to_owned(),
                version: 2,
                durable: true,
                created: 3,
                data: json!({
                    "sessionID": "ses_slim",
                    "assistantMessageID": "msg_1",
                    "id": "call_1",
                    "content": [{ "type": "text", "text": big_output }],
                    "metadata": { "files": [{ "patch": big_output }] },
                    "executed": true
                }),
            })
            .await
            .unwrap();
        store
            .append_event(NewEvent {
                id: "evt_reason_big".to_owned(),
                aggregate_id: "ses_slim".to_owned(),
                kind: "session.reasoning.ended".to_owned(),
                version: 1,
                durable: true,
                created: 4,
                data: json!({
                    "sessionID": "ses_slim",
                    "assistantMessageID": "msg_1",
                    "ordinal": 0,
                    "text": big_output
                }),
            })
            .await
            .unwrap();

        let dry = store
            .slim_redundant_events(SlimOptions {
                min_bytes: 512,
                apply: false,
                only_idle: true,
            })
            .await
            .unwrap();
        assert!(!dry.applied);
        assert_eq!(dry.candidates, 2);
        assert_eq!(dry.slimmed, 0);
        assert!(dry.saved_bytes > 10_000);

        let applied = store
            .slim_redundant_events(SlimOptions {
                min_bytes: 512,
                apply: true,
                only_idle: true,
            })
            .await
            .unwrap();
        assert!(applied.applied);
        assert_eq!(applied.slimmed, 2);

        let events = store.events_after("ses_slim", 0, 10).await.unwrap();
        let tool: SessionToolSuccess = serde_json::from_value(events[0].data.clone()).unwrap();
        assert!(tool.executed);
        assert_eq!(tool.id, "call_1");
        let reasoning: SessionReasoningEnded =
            serde_json::from_value(events[1].data.clone()).unwrap();
        assert_eq!(reasoning.ordinal, 0);
        assert!(reasoning.text.contains("slimmed reasoning payload"));

        // Second pass finds zero remaining candidates.
        let again = store
            .slim_redundant_events(SlimOptions {
                min_bytes: 512,
                apply: true,
                only_idle: true,
            })
            .await
            .unwrap();
        assert_eq!(again.candidates, 0);
    }

    #[tokio::test]
    async fn message_fts_indexes_text_and_skips_patches() {
        let store = Store::open_memory().await.unwrap();
        store
            .create_session(NewSession {
                id: "ses_fts".to_owned(),
                parent_id: None,
                project_id: "prj_1".to_owned(),
                directory: "/tmp".to_owned(),
                title: Some("fts".to_owned()),
                agent: None,
                model: None,
                metadata: None,
                permissions: None,
                time_created: 1,
            })
            .await
            .unwrap();
        store
            .append_message(NewMessage {
                id: "msg_fts_1".to_owned(),
                session_id: "ses_fts".to_owned(),
                kind: "assistant".to_owned(),
                time_created: 2,
                data: json!({
                    "content": [
                        { "type": "text", "text": "Implemented quantum widget optimization" },
                        {
                            "type": "tool",
                            "id": "call_1",
                            "name": "edit",
                            "state": {
                                "status": "completed",
                                "input": { "path": "src/widget.rs" },
                                "metadata": { "files": [{ "patch": "secretpatchtoken" }] }
                            }
                        }
                    ]
                }),
            })
            .await
            .unwrap();

        let hits = store.search_messages_fts("quantum", 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "ses_fts");
        assert_eq!(hits[0].message_id, "msg_fts_1");

        // Patches must not pollute the FTS index.
        let patch_hits = store
            .search_messages_fts("secretpatchtoken", 10)
            .await
            .unwrap();
        assert!(patch_hits.is_empty());
    }
}
