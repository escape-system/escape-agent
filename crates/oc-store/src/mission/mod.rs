//! Durable P1 mission/work ledger (`docs/34-mission-runtime.md` §5.1, §7.3).
//!
//! The ledger is event-sourced through `mission_event` and exposes focused
//! repositories for missions, plan nodes, policy denials and idempotent
//! deliveries. All timestamps are epoch milliseconds and JSON columns are TEXT.

mod audit;
mod events;
mod plan;
mod repo;
mod types;

pub use types::{
    MissionDeliveryRow, MissionEventRow, MissionRow, MissionUpdate, NewMission, NewMissionEvent,
    NewPlanNode, PlanNodeRow, PolicyDeniedRow,
};

pub(crate) use events::append_event_tx;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::db;
use crate::error::StoreError;

/// Optional metadata columns copied onto a mirrored `mission_event` row.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct EventMeta<'a> {
    pub(crate) session_id: Option<&'a str>,
    pub(crate) actor_session_id: Option<&'a str>,
    pub(crate) repo_root: Option<&'a str>,
    pub(crate) snapshot_hash: Option<&'a str>,
}

pub(crate) fn clamp_limit(limit: usize) -> usize {
    if limit == 0 { 50 } else { limit.min(500) }
}

/// Resolves the root session id for a session, falling back to the session id
/// itself when no `session_v2` row exists (P0 tests append events directly).
pub(crate) fn resolve_root_session(
    connection: &Connection,
    session_id: &str,
) -> Result<String, StoreError> {
    let root: Option<String> = connection
        .query_row(
            "SELECT root_id FROM session_v2 WHERE id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(root
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| session_id.to_owned()))
}

/// Returns the active mission id for the session's root session, if any.
pub(crate) fn resolve_active_mission_id(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<String>, StoreError> {
    let root = resolve_root_session(connection, session_id)?;
    let id: Option<String> = connection
        .query_row(
            "SELECT id FROM mission
             WHERE root_session_id = ?1 AND status = 'active'
             ORDER BY created DESC LIMIT 1",
            [&root],
            |row| row.get(0),
        )
        .optional()?;
    Ok(id)
}

/// Prefers an explicit payload `missionID` and otherwise resolves the active
/// mission for the session's root.
pub(crate) fn resolve_mission_id(
    connection: &Connection,
    payload_mission_id: Option<&str>,
    session_id: &str,
) -> Result<Option<String>, StoreError> {
    if let Some(id) = payload_mission_id.filter(|value| !value.is_empty()) {
        return Ok(Some(id.to_owned()));
    }
    resolve_active_mission_id(connection, session_id)
}

pub(crate) fn next_mission_seq(
    transaction: &Transaction<'_>,
    mission_id: &str,
) -> Result<i64, StoreError> {
    let next: i64 = transaction.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM mission_event WHERE mission_id = ?1",
        [mission_id],
        |row| row.get(0),
    )?;
    Ok(next)
}

/// Mirrors a durable session event into `mission_event` with a dense per-mission
/// seq. A duplicate event id is ignored safely without consuming a seq.
pub(crate) fn mirror_event_in_tx(
    transaction: &Transaction<'_>,
    mission_id: &str,
    event_id: &str,
    kind: &str,
    created: i64,
    data: &Value,
    meta: EventMeta<'_>,
) -> Result<bool, StoreError> {
    let existing: Option<i64> = transaction
        .query_row(
            "SELECT 1 FROM mission_event WHERE id = ?1",
            [event_id],
            |row| row.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Ok(false);
    }
    let seq = next_mission_seq(transaction, mission_id)?;
    let data_json = db::encode_json(data)?;
    let changed = transaction.execute(
        "INSERT OR IGNORE INTO mission_event
            (id, mission_id, seq, created, kind, session_id, actor_session_id, repo_root,
             snapshot_hash, data_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            event_id,
            mission_id,
            seq,
            created,
            kind,
            meta.session_id,
            meta.actor_session_id,
            meta.repo_root,
            meta.snapshot_hash,
            data_json
        ],
    )?;
    Ok(changed > 0)
}
