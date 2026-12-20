use rusqlite::{OptionalExtension, Row, params};
use serde_json::Value;

use crate::db::{Store, in_tx};
use crate::error::StoreError;

use super::types::SessionNodeRow;

const NODE_COLUMNS: &str = "id, parent_id, root_id, depth, role, spawn_allowed, child_count, \
agent, model, time_busy, time_idle, idle_outcome, time_archived, time_suspended, idle_reason, \
json_extract(metadata, '$.peerID'), json_extract(metadata, '$.coordinatorID')";

impl Store {
    /// Loads one subagent-tree row.
    ///
    /// `status` is derived, in order: `archived` when the session is archived;
    /// `busy` when `time_busy` is newer than `time_idle`; `suspended` when an
    /// execution claim is present; `failed`/`interrupted` when that was the
    /// last idle outcome; otherwise `idle`.
    pub async fn session_node(&self, id: &str) -> Result<Option<SessionNodeRow>, StoreError> {
        let id = id.to_owned();
        self.read(move |connection| {
            let sql = format!("SELECT {NODE_COLUMNS} FROM session_v2 WHERE id = ?1");
            let row = connection
                .query_row(&sql, [&id], |row| Ok(node_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Lists the direct children of a session, oldest first.
    pub async fn children(&self, id: &str) -> Result<Vec<SessionNodeRow>, StoreError> {
        let id = id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {NODE_COLUMNS} FROM session_v2
                 WHERE parent_id = ?1 ORDER BY time_created ASC, id ASC"
            );
            let mut statement = connection.prepare_cached(&sql)?;
            let mut rows = statement.query([&id])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(node_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Lists peer sessions linked to `id` via `metadata.peerID`, oldest first.
    pub async fn peers(&self, id: &str) -> Result<Vec<SessionNodeRow>, StoreError> {
        let id = id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {NODE_COLUMNS} FROM session_v2
                 WHERE json_extract(metadata, '$.peerID') = ?1
                 ORDER BY time_created ASC, id ASC"
            );
            let mut statement = connection.prepare_cached(&sql)?;
            let mut rows = statement.query([&id])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(node_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Loads `root_id`, its descendants, and attached peers in a single query, capped at `limit`.
    pub async fn session_tree(
        &self,
        root_id: &str,
        limit: usize,
    ) -> Result<Vec<SessionNodeRow>, StoreError> {
        let root_id = root_id.to_owned();
        let cap = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        self.read(move |connection| {
            let sql = format!(
                "WITH RECURSIVE tree(id) AS (
                     SELECT id FROM session_v2 WHERE id = ?1
                     UNION
                     SELECT s.id FROM session_v2 s
                     JOIN tree t
                       ON s.parent_id = t.id
                       OR json_extract(s.metadata, '$.peerID') = t.id
                 )
                 SELECT {NODE_COLUMNS} FROM session_v2
                 WHERE id IN (SELECT id FROM tree)
                 ORDER BY depth ASC, time_created ASC, id ASC
                 LIMIT ?2"
            );
            let mut statement = connection.prepare_cached(&sql)?;
            let mut rows = statement.query(params![&root_id, cap])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(node_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Adjusts a session's `child_count`, clamped at zero, in one statement.
    pub async fn increment_child_count(&self, id: &str, delta: i32) -> Result<(), StoreError> {
        let id = id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let changed = transaction.execute(
                    "UPDATE session_v2 SET child_count = max(0, child_count + ?2) WHERE id = ?1",
                    params![&id, i64::from(delta)],
                )?;
                if changed == 0 {
                    return Err(StoreError::NotFound(format!("session {id}")));
                }
                Ok(())
            })
        })
        .await
    }
}

fn node_row(row: &Row<'_>) -> Result<SessionNodeRow, StoreError> {
    let id: String = row.get(0)?;
    let parent_id: Option<String> = row.get(1)?;
    let root_id: Option<String> = row.get(2)?;
    let depth: i64 = row.get(3)?;
    let role: Option<String> = row.get(4)?;
    let spawn_allowed: i64 = row.get(5)?;
    let child_count: i64 = row.get(6)?;
    let agent: Option<String> = row.get(7)?;
    let model: Option<String> = row.get(8)?;
    let busy: Option<i64> = row.get(9)?;
    let idle: Option<i64> = row.get(10)?;
    let outcome: Option<String> = row.get(11)?;
    let archived: Option<i64> = row.get(12)?;
    let suspended: Option<i64> = row.get(13)?;
    let idle_reason: Option<String> = row.get(14)?;
    let peer_id: Option<String> = row.get(15)?;
    let coordinator_id: Option<String> = row.get(16)?;
    Ok(SessionNodeRow {
        status: node_status(archived, busy, idle, outcome.as_deref(), suspended),
        root_id: root_id.unwrap_or_else(|| id.clone()),
        id,
        parent_id,
        depth: u32::try_from(depth).unwrap_or_default(),
        role: role.unwrap_or_else(|| "primary".to_owned()),
        spawn_allowed: spawn_allowed != 0,
        child_count: u32::try_from(child_count).unwrap_or_default(),
        agent: agent.unwrap_or_else(|| "engineer".to_owned()),
        model: model.and_then(|raw| compact_model(&raw)),
        idle_reason: idle_reason
            .filter(|reason| crate::session::keeps_idle_reason(outcome.as_deref(), reason)),
        peer_id: peer_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty()),
        coordinator_id: coordinator_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty()),
    })
}

fn node_status(
    archived: Option<i64>,
    busy: Option<i64>,
    idle: Option<i64>,
    outcome: Option<&str>,
    suspended: Option<i64>,
) -> String {
    if archived.is_some() {
        return "archived".to_owned();
    }
    if let Some(busy) = busy
        && idle.is_none_or(|idle| busy > idle)
    {
        return "busy".to_owned();
    }
    if suspended.is_some() {
        return "suspended".to_owned();
    }
    match outcome {
        Some("failed") => "failed",
        Some("interrupted") => "interrupted",
        Some("succeeded" | "completed" | "step_limit") => "completed",
        _ => "idle",
    }
    .to_owned()
}

fn compact_model(raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let provider = value.get("providerID")?.as_str()?;
    let id = value.get("id")?.as_str()?;
    match value
        .get("variant")
        .and_then(Value::as_str)
        .filter(|variant| !variant.is_empty())
    {
        Some(variant) => Some(format!("{provider}/{id}#{variant}")),
        None => Some(format!("{provider}/{id}")),
    }
}
