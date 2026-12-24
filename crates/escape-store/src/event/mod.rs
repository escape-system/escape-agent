//! Durable event log and the synchronous phase-1 projections.
//!
//! `append_event` reserves the dense per-session `seq`, projects the event and
//! inserts the `event` row in a single transaction. Ephemeral events reserve no
//! sequence and persist nothing (they return `0`). Event kinds we do not project
//! still reserve a seq and persist the row; they simply mutate no rows.

mod project;
mod project_inbox;
mod project_mission;

use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::db::{self, Store, in_tx};
use crate::error::StoreError;

use project::project;

/// Input for appending a durable event.
#[derive(Debug, Clone)]
pub struct NewEvent {
    /// Event id (`evt_…`).
    pub id: String,
    /// Aggregate (session) the sequence belongs to.
    pub aggregate_id: String,
    /// Event kind without its version (`session.renamed`).
    pub kind: String,
    /// Wire event payload.
    pub data: Value,
    /// `true` for durable events; ephemeral ones reserve no sequence.
    pub durable: bool,
    /// Event version; stored as `<kind>.<version>`.
    pub version: u32,
    /// Creation time in epoch milliseconds.
    pub created: i64,
}

/// A stored event as read back from the log.
#[derive(Debug, Clone)]
pub struct StoredEvent {
    /// Event id.
    pub id: String,
    /// Aggregate (session) id.
    pub aggregate_id: String,
    /// Dense per-aggregate sequence number.
    pub seq: i64,
    /// Event kind without its version.
    pub kind: String,
    /// Event version.
    pub version: u32,
    /// Wire event payload.
    pub data: Value,
    /// Creation time in epoch milliseconds.
    pub created: i64,
}

impl Store {
    /// Appends an event, projects it and returns its sequence number.
    ///
    /// Durable events get the next dense sequence for the aggregate and their
    /// `event` row is persisted; `durable == false` returns `0` and writes
    /// nothing.
    pub async fn append_event(&self, event: NewEvent) -> Result<i64, StoreError> {
        if event.kind.is_empty() {
            return Err(StoreError::Invalid(
                "event kind must not be empty".to_owned(),
            ));
        }
        if event.version == 0 {
            return Err(StoreError::Invalid(
                "event version must be at least 1".to_owned(),
            ));
        }
        if !event.durable {
            return Ok(0);
        }
        let NewEvent {
            id,
            aggregate_id,
            kind,
            data,
            version,
            created,
            ..
        } = event;
        let stored_type = format!("{kind}.{version}");
        let encoded = db::encode_json(&data)?;
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let existing: Option<i64> = transaction
                    .query_row("SELECT 1 FROM event WHERE id = ?1", [&id], |row| row.get(0))
                    .optional()?;
                if existing.is_some() {
                    return Err(StoreError::Conflict(format!("event {id} already exists")));
                }
                let seq = db::next_seq(transaction, &aggregate_id)?;
                transaction.execute(
                    "INSERT INTO event (id, aggregate_id, seq, created, type, data)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![&id, &aggregate_id, seq, created, &stored_type, &encoded],
                )?;
                project(transaction, &id, &kind, seq, created, &data)?;
                Ok(seq)
            })
        })
        .await
    }

    /// Reads durable events after `after`, oldest first.
    pub async fn events_after(
        &self,
        session_id: &str,
        after: i64,
        limit: usize,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let limit = if limit == 0 { 200 } else { limit.min(1_000) };
        let aggregate = session_id.to_owned();
        self.read(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, aggregate_id, seq, created, type, data
                 FROM event WHERE aggregate_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
            )?;
            let mut rows = statement.query(params![
                &aggregate,
                after,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])?;
            let mut events = Vec::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let aggregate_id: String = row.get(1)?;
                let seq: i64 = row.get(2)?;
                let created: i64 = row.get(3)?;
                let stored_type: String = row.get(4)?;
                let data: String = row.get(5)?;
                let (kind, version) = split_type(&stored_type, &id)?;
                events.push(StoredEvent {
                    id,
                    aggregate_id,
                    seq,
                    kind,
                    version,
                    data: db::decode_json(&data)?,
                    created,
                });
            }
            Ok(events)
        })
        .await
    }

    /// Reads durable events of `kind` occurring strictly after the session's
    /// newest terminal event (or from seq 0 if none exists), avoiding a full-log scan.
    pub async fn events_in_open_window(
        &self,
        session_id: &str,
        terminal_kinds: &[&str],
        kind: &str,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let aggregate = session_id.to_owned();
        let terminal_bounds: Vec<(String, String)> = terminal_kinds
            .iter()
            .map(|item| kind_prefix_bounds(item))
            .collect();
        let (kind_start, kind_end) = kind_prefix_bounds(kind);
        self.read(move |connection| {
            let mut last_terminal = 0_i64;
            let mut term_stmt = connection.prepare_cached(
                "SELECT COALESCE(MAX(seq), 0)
                 FROM event
                 WHERE aggregate_id = ?1 AND type >= ?2 AND type < ?3",
            )?;
            for (start, end) in &terminal_bounds {
                let seq: i64 =
                    term_stmt.query_row(params![&aggregate, start, end], |row| row.get(0))?;
                if seq > last_terminal {
                    last_terminal = seq;
                }
            }
            let mut statement = connection.prepare_cached(
                "SELECT id, aggregate_id, seq, created, type, data
                 FROM event
                 WHERE aggregate_id = ?1 AND type >= ?2 AND type < ?3 AND seq > ?4
                 ORDER BY seq ASC",
            )?;
            let mut rows =
                statement.query(params![&aggregate, &kind_start, &kind_end, last_terminal])?;
            let mut events = Vec::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let aggregate_id: String = row.get(1)?;
                let seq: i64 = row.get(2)?;
                let created: i64 = row.get(3)?;
                let stored_type: String = row.get(4)?;
                let data: String = row.get(5)?;
                let (kind, version) = split_type(&stored_type, &id)?;
                events.push(StoredEvent {
                    id,
                    aggregate_id,
                    seq,
                    kind,
                    version,
                    data: db::decode_json(&data)?,
                    created,
                });
            }
            Ok(events)
        })
        .await
    }
}

/// Returns the half-open `BINARY` byte bounds matching `<kind>.<version>`.
/// `'/'` (0x2F) immediately follows `'.'` (0x2E), enabling index range scans
/// on `event_aggregate_type_seq` without `LIKE` wildcard or collation hazards.
fn kind_prefix_bounds(kind: &str) -> (String, String) {
    (format!("{kind}."), format!("{kind}/"))
}

fn split_type(stored_type: &str, event_id: &str) -> Result<(String, u32), StoreError> {
    let Some((kind, version)) = stored_type.rsplit_once('.') else {
        return Err(StoreError::Corrupt(format!(
            "event {event_id} type {stored_type:?} has no version"
        )));
    };
    let version = version.parse::<u32>().map_err(|_| {
        StoreError::Corrupt(format!(
            "event {event_id} version {version:?} is not a number"
        ))
    })?;
    Ok((kind.to_owned(), version))
}

#[cfg(test)]
mod fallback_projection_tests {
    use serde_json::json;

    use crate::{NewEvent, NewSession, Store};

    #[tokio::test]
    async fn model_fallback_event_rewrites_the_session_model() {
        let store = Store::open_memory().await.expect("memory store");
        store
            .create_session(NewSession {
                id: "ses_fallback".to_owned(),
                parent_id: None,
                project_id: "prj_1".to_owned(),
                directory: "/tmp/fallback".to_owned(),
                title: None,
                agent: None,
                model: Some(json!({"providerID": "google", "id": "gemini-3-pro"})),
                metadata: None,
                permissions: None,
                time_created: 1_000,
            })
            .await
            .expect("session");
        store
            .append_event(NewEvent {
                id: "evt_fallback".to_owned(),
                aggregate_id: "ses_fallback".to_owned(),
                kind: "session.model.fallback".to_owned(),
                data: json!({
                    "sessionID": "ses_fallback",
                    "from": {"providerID": "google", "id": "gemini-3-pro"},
                    "to": {"providerID": "opencode-go", "id": "glm-5.3-flash"},
                    "kind": "empty_response"
                }),
                durable: true,
                version: 1,
                created: 2_000,
            })
            .await
            .expect("event");
        let session = store
            .get_session("ses_fallback")
            .await
            .expect("get")
            .expect("present");
        assert_eq!(session["model"]["providerID"], "opencode-go");
        assert_eq!(session["model"]["id"], "glm-5.3-flash");
    }
}
