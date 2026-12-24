//! Policy-denial audit rows and idempotent delivery claims
//! (`docs/34-mission-runtime.md` §7.3).

use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Row, params, params_from_iter};

use crate::db::{Store, in_tx};
use crate::error::StoreError;

use super::clamp_limit;
use super::types::{MissionDeliveryRow, PolicyDeniedRow};

const POLICY_DENIED_COLUMNS: &str = "id, mission_id, session_id, actor_agent, tool_call_id, \
tool, action, resource, reason_code, alternative_json, source, message, created";
const DELIVERY_COLUMNS: &str =
    "idempotency_key, mission_id, direction, session_id, ref_id, created";

impl Store {
    /// Inserts a policy-denial audit row directly. Duplicate ids are `Conflict`.
    pub async fn insert_policy_denied(&self, row: PolicyDeniedRow) -> Result<(), StoreError> {
        ensure_non_empty(&row.id, "policy denied id")?;
        ensure_non_empty(&row.session_id, "policy denied session id")?;
        let PolicyDeniedRow {
            id,
            mission_id,
            session_id,
            actor_agent,
            tool_call_id,
            tool,
            action,
            resource,
            reason_code,
            alternative_json,
            source,
            message,
            created,
        } = row;
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let duplicate: Option<i64> = transaction
                    .query_row("SELECT 1 FROM policy_denied WHERE id = ?1", [&id], |row| {
                        row.get(0)
                    })
                    .optional()?;
                if duplicate.is_some() {
                    return Err(StoreError::Conflict(format!(
                        "policy denied {id} already exists"
                    )));
                }
                transaction.execute(
                    "INSERT INTO policy_denied
                        (id, mission_id, session_id, actor_agent, tool_call_id, tool, action,
                         resource, reason_code, alternative_json, source, message, created)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        &id,
                        &mission_id,
                        &session_id,
                        &actor_agent,
                        &tool_call_id,
                        &tool,
                        &action,
                        &resource,
                        &reason_code,
                        &alternative_json,
                        &source,
                        &message,
                        created
                    ],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Lists policy denials newest first with optional session/mission filters.
    /// `limit == 0` uses 50; values above 500 are clamped.
    pub async fn list_policy_denied(
        &self,
        session_id: Option<&str>,
        mission_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<PolicyDeniedRow>, StoreError> {
        let limit = clamp_limit(limit);
        let session_id = session_id.map(str::to_owned);
        let mission_id = mission_id.map(str::to_owned);
        self.read(move |connection| {
            let mut sql = format!("SELECT {POLICY_DENIED_COLUMNS} FROM policy_denied WHERE 1 = 1");
            let mut values: Vec<SqlValue> = Vec::new();
            if let Some(session_id) = &session_id {
                sql.push_str(" AND session_id = ?");
                values.push(SqlValue::Text(session_id.clone()));
            }
            if let Some(mission_id) = &mission_id {
                sql.push_str(" AND mission_id = ?");
                values.push(SqlValue::Text(mission_id.clone()));
            }
            sql.push_str(" ORDER BY created DESC, id DESC LIMIT ?");
            values.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(values))?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(policy_denied_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Claims an idempotency key via `INSERT OR IGNORE`; returns `true` when a
    /// new row was inserted and `false` for a duplicate claim.
    pub async fn claim_delivery(
        &self,
        idempotency_key: &str,
        mission_id: &str,
        direction: &str,
        session_id: Option<&str>,
        ref_id: &str,
        created: i64,
    ) -> Result<bool, StoreError> {
        ensure_non_empty(idempotency_key, "delivery idempotency key")?;
        ensure_non_empty(mission_id, "delivery mission id")?;
        ensure_non_empty(ref_id, "delivery ref id")?;
        if !matches!(direction, "in" | "out") {
            return Err(StoreError::Invalid(format!(
                "delivery direction must be in or out, got {direction:?}"
            )));
        }
        let idempotency_key = idempotency_key.to_owned();
        let mission_id = mission_id.to_owned();
        let direction = direction.to_owned();
        let session_id = session_id.map(str::to_owned);
        let ref_id = ref_id.to_owned();
        self.write(move |connection| {
            let changed = connection.execute(
                "INSERT OR IGNORE INTO mission_delivery
                    (idempotency_key, mission_id, direction, session_id, ref_id, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    &idempotency_key,
                    &mission_id,
                    &direction,
                    &session_id,
                    &ref_id,
                    created
                ],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Removes an idempotency claim (used when the guarded side effect fails to
    /// enqueue so a later retry is not permanently poisoned).
    pub async fn release_delivery(&self, idempotency_key: &str) -> Result<bool, StoreError> {
        let idempotency_key = idempotency_key.to_owned();
        self.write(move |connection| {
            let changed = connection.execute(
                "DELETE FROM mission_delivery WHERE idempotency_key = ?1",
                params![&idempotency_key],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Lists delivery claims for a mission, newest first (capped at 500).
    pub async fn list_deliveries(
        &self,
        mission_id: &str,
        limit: usize,
    ) -> Result<Vec<MissionDeliveryRow>, StoreError> {
        let limit = clamp_limit(limit);
        let mission_id = mission_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {DELIVERY_COLUMNS} FROM mission_delivery
                 WHERE mission_id = ?1
                 ORDER BY created DESC, idempotency_key DESC LIMIT ?2"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params![
                &mission_id,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(delivery_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Counts delivery claims whose idempotency key starts with `prefix`.
    pub async fn count_delivery_prefix(&self, prefix: &str) -> Result<usize, StoreError> {
        let prefix = prefix.to_owned();
        self.read(move |connection| {
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM mission_delivery
                 WHERE substr(idempotency_key, 1, length(?1)) = ?1",
                [&prefix],
                |row| row.get(0),
            )?;
            Ok(usize::try_from(count).unwrap_or(0))
        })
        .await
    }
}

fn policy_denied_row(row: &Row<'_>) -> Result<PolicyDeniedRow, StoreError> {
    Ok(PolicyDeniedRow {
        id: row.get(0)?,
        mission_id: row.get(1)?,
        session_id: row.get(2)?,
        actor_agent: row.get(3)?,
        tool_call_id: row.get(4)?,
        tool: row.get(5)?,
        action: row.get(6)?,
        resource: row.get(7)?,
        reason_code: row.get(8)?,
        alternative_json: row.get(9)?,
        source: row.get(10)?,
        message: row.get(11)?,
        created: row.get(12)?,
    })
}

fn delivery_row(row: &Row<'_>) -> Result<MissionDeliveryRow, StoreError> {
    Ok(MissionDeliveryRow {
        idempotency_key: row.get(0)?,
        mission_id: row.get(1)?,
        direction: row.get(2)?,
        session_id: row.get(3)?,
        ref_id: row.get(4)?,
        created: row.get(5)?,
    })
}

fn ensure_non_empty(value: &str, label: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label} must not be empty")));
    }
    Ok(())
}
