//! Durable conveyor job history (`job` table + legacy `lane_ticket` read bridge).

use std::collections::HashSet;

use rusqlite::params;
use serde_json::Value;

use crate::db::{DEFAULT_LIMIT, MAX_LIMIT, Store, in_tx};
use crate::error::StoreError;

struct StoredJob {
    id: String,
    kind: String,
    lane: String,
    state_kind: String,
    queued: i64,
    run_at: Option<i64>,
    notify_session_id: Option<String>,
    payload_json: String,
}

impl StoredJob {
    fn parse(value: &Value) -> Result<Self, StoreError> {
        let obj = value
            .as_object()
            .ok_or_else(|| StoreError::Invalid("job must be a JSON object".to_owned()))?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| StoreError::Invalid("job id must be a non-empty string".to_owned()))?
            .to_owned();
        let lane = obj
            .get("lane")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| StoreError::Invalid("job lane must be a non-empty string".to_owned()))?
            .to_owned();
        let queued = obj
            .get("queuedMs")
            .and_then(Value::as_i64)
            .ok_or_else(|| StoreError::Invalid("job queuedMs must be an integer".to_owned()))?;
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("command")
            .to_owned();
        let state_obj = obj
            .get("state")
            .and_then(Value::as_object)
            .ok_or_else(|| StoreError::Invalid("job state must be an object".to_owned()))?;
        let state_kind = state_obj
            .get("state")
            .and_then(Value::as_str)
            .ok_or_else(|| StoreError::Invalid("job state.state must be a string".to_owned()))?
            .to_owned();
        let run_at = state_obj.get("runAtMs").and_then(Value::as_i64);
        let notify_session_id = obj
            .get("notifySessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let payload_json = serde_json::to_string(value)
            .map_err(|e| StoreError::Invalid(format!("serialize job payload: {e}")))?;

        Ok(Self {
            id,
            kind,
            lane,
            state_kind,
            queued,
            run_at,
            notify_session_id,
            payload_json,
        })
    }
}

impl Store {
    /// Inserts or updates a persisted job snapshot atomically in SQLite.
    pub async fn save_job(&self, job: &Value) -> Result<(), StoreError> {
        let row = StoredJob::parse(job)?;
        self.write(move |connection| {
            in_tx(connection, |tx| {
                tx.execute(
                    "INSERT INTO job
                        (id, kind, lane, state_kind, queued, run_at, notify_session_id, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(id) DO UPDATE SET
                        kind = excluded.kind,
                        lane = excluded.lane,
                        state_kind = excluded.state_kind,
                        queued = excluded.queued,
                        run_at = excluded.run_at,
                        notify_session_id = excluded.notify_session_id,
                        payload_json = excluded.payload_json",
                    params![
                        row.id,
                        row.kind,
                        row.lane,
                        row.state_kind,
                        row.queued,
                        row.run_at,
                        row.notify_session_id.as_deref(),
                        row.payload_json,
                    ],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Lists job snapshots newest first (`limit = 0` uses [`DEFAULT_LIMIT`]).
    pub async fn jobs(&self, limit: usize) -> Result<Vec<Value>, StoreError> {
        let cap = if limit == 0 {
            DEFAULT_LIMIT
        } else {
            limit.min(MAX_LIMIT)
        };
        let cap_i64 = i64::try_from(cap).unwrap_or(i64::from(i32::MAX));
        self.read(move |connection| {
            let mut stmt = connection
                .prepare("SELECT payload_json FROM job ORDER BY queued DESC, id DESC LIMIT ?1")?;
            let rows = stmt.query_map(params![cap_i64], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for item in rows {
                let raw = item?;
                let val: Value = serde_json::from_str(&raw)
                    .map_err(|e| StoreError::Corrupt(format!("corrupt job payload: {e}")))?;
                out.push(val);
            }
            Ok(out)
        })
        .await
    }

    /// Loads every persisted job (`job` rows + unmigrated historical `lane_ticket`
    /// rows), oldest first, for boot restore.
    pub async fn jobs_all(&self) -> Result<Vec<Value>, StoreError> {
        let legacy = self.lane_tickets_all().await?;
        self.read(move |connection| {
            let mut stmt = connection
                .prepare("SELECT id, payload_json FROM job ORDER BY queued ASC, id ASC")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for item in rows {
                let (id, raw) = item?;
                let val: Value = serde_json::from_str(&raw)
                    .map_err(|e| StoreError::Corrupt(format!("corrupt job payload: {e}")))?;
                seen.insert(id);
                out.push(val);
            }
            for ticket in &legacy {
                let id = ticket.get("id").and_then(Value::as_str).unwrap_or_default();
                if !id.is_empty() && !seen.contains(id) {
                    out.push(ticket.clone());
                }
            }
            Ok(out)
        })
        .await
    }
}
