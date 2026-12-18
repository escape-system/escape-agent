use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, Row, params, params_from_iter};
use serde_json::{Map, Value, json};

use crate::db::{Store, in_tx, now_ms};
use crate::error::StoreError;

use super::types::{GoalPatch, NewGoal};

const GOAL_COLUMNS: &str = "id, root_id, objective, criteria, status, rounds, stalls, \
last_progress, evidence, model, time_created, time_updated, wait_started_ms, wait_until_ms";

impl Store {
    /// Inserts a new active goal. An active goal already registered for the
    /// root is a `Conflict`.
    pub async fn set_goal(&self, new: NewGoal) -> Result<Value, StoreError> {
        if new.objective.trim().is_empty() {
            return Err(StoreError::Invalid(
                "goal objective must not be empty".to_owned(),
            ));
        }
        let criteria = encode_list(&new.criteria)?;
        let NewGoal {
            id,
            root_id,
            objective,
            model,
            time_created,
            ..
        } = new;
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let active: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM goal WHERE root_id = ?1 AND status = 'active'",
                        [&root_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if active.is_some() {
                    return Err(StoreError::Conflict(format!(
                        "root {root_id} already has an active goal"
                    )));
                }
                let duplicate: Option<i64> = transaction
                    .query_row("SELECT 1 FROM goal WHERE id = ?1", [&id], |row| row.get(0))
                    .optional()?;
                if duplicate.is_some() {
                    return Err(StoreError::Conflict(format!("goal {id} already exists")));
                }
                transaction
                    .execute(
                        "INSERT INTO goal
                            (id, root_id, objective, criteria, status, rounds, stalls,
                             evidence, model, time_created, time_updated)
                         VALUES (?1, ?2, ?3, ?4, 'active', 0, 0, '[]', ?5, ?6, ?6)",
                        params![&id, &root_id, &objective, &criteria, &model, time_created],
                    )
                    .map_err(map_goal_conflict)?;
                let sql = format!("SELECT {GOAL_COLUMNS} FROM goal WHERE id = ?1");
                let row = transaction
                    .query_row(&sql, [&id], |row| Ok(goal_value(row)))
                    .optional()?;
                row.transpose()?
                    .ok_or_else(|| StoreError::NotFound(format!("goal {id}")))
            })
        })
        .await
    }

    /// Loads the current goal for a root: the latest `active` goal, then the
    /// latest `paused`/`blocked` one, otherwise the latest goal of any status.
    pub async fn get_goal(&self, root_id: &str) -> Result<Option<Value>, StoreError> {
        let root_id = root_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {GOAL_COLUMNS} FROM goal WHERE root_id = ?1
                 ORDER BY CASE status
                              WHEN 'active' THEN 0
                              WHEN 'paused' THEN 1
                              WHEN 'blocked' THEN 2
                              ELSE 3
                          END,
                          time_updated DESC, id DESC
                 LIMIT 1"
            );
            let row = connection
                .query_row(&sql, [&root_id], |row| Ok(goal_value(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Applies a patch to a goal. Unknown ids yield `None`; moving a goal to
    /// `active` while another active goal exists for the root is a `Conflict`.
    pub async fn update_goal(
        &self,
        id: &str,
        patch: GoalPatch,
    ) -> Result<Option<Value>, StoreError> {
        if let Some(status) = &patch.status
            && status.trim().is_empty()
        {
            return Err(StoreError::Invalid(
                "goal status must not be empty".to_owned(),
            ));
        }
        let id = id.to_owned();
        let time = now_ms();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let mut assignments: Vec<&'static str> = Vec::new();
                let mut values: Vec<SqlValue> = Vec::new();
                if let Some(status) = &patch.status {
                    assignments.push("status = ?");
                    values.push(SqlValue::Text(status.clone()));
                }
                if let Some(rounds) = patch.rounds {
                    assignments.push("rounds = ?");
                    values.push(SqlValue::Integer(i64::from(rounds)));
                }
                if let Some(stalls) = patch.stalls {
                    assignments.push("stalls = ?");
                    values.push(SqlValue::Integer(i64::from(stalls)));
                }
                if let Some(last_progress) = patch.last_progress {
                    assignments.push("last_progress = ?");
                    values.push(SqlValue::Integer(last_progress));
                }
                if let Some(evidence) = &patch.evidence {
                    assignments.push("evidence = ?");
                    values.push(SqlValue::Text(encode_list(evidence)?));
                }
                if let Some(wait_started) = patch.wait_started_ms {
                    assignments.push("wait_started_ms = ?");
                    values.push(match wait_started {
                        Some(ms) => SqlValue::Integer(ms),
                        None => SqlValue::Null,
                    });
                }
                if let Some(wait_until) = patch.wait_until_ms {
                    assignments.push("wait_until_ms = ?");
                    values.push(match wait_until {
                        Some(ms) => SqlValue::Integer(ms),
                        None => SqlValue::Null,
                    });
                }
                assignments.push("time_updated = ?");
                values.push(SqlValue::Integer(time));
                values.push(SqlValue::Text(id.clone()));
                let sql = format!("UPDATE goal SET {} WHERE id = ?", assignments.join(", "));
                let changed = transaction
                    .execute(&sql, params_from_iter(values.iter()))
                    .map_err(map_goal_conflict)?;
                if changed == 0 {
                    return Ok(None);
                }
                let read = format!("SELECT {GOAL_COLUMNS} FROM goal WHERE id = ?1");
                let row = transaction
                    .query_row(&read, [&id], |row| Ok(goal_value(row)))
                    .optional()?;
                row.transpose()
            })
        })
        .await
    }

    /// Lists every goal recorded for a root, newest first.
    pub async fn list_goals(&self, root_id: &str) -> Result<Vec<Value>, StoreError> {
        let root_id = root_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {GOAL_COLUMNS} FROM goal WHERE root_id = ?1
                 ORDER BY time_created DESC, id DESC"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query([&root_id])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(goal_value(row)?);
            }
            Ok(items)
        })
        .await
    }
}

fn goal_value(row: &Row<'_>) -> Result<Value, StoreError> {
    let id: String = row.get(0)?;
    let root_id: String = row.get(1)?;
    let objective: String = row.get(2)?;
    let criteria: Option<String> = row.get(3)?;
    let status: String = row.get(4)?;
    let rounds: Option<i64> = row.get(5)?;
    let stalls: Option<i64> = row.get(6)?;
    let last_progress: Option<i64> = row.get(7)?;
    let evidence: Option<String> = row.get(8)?;
    let model: Option<String> = row.get(9)?;
    let time_created: Option<i64> = row.get(10)?;
    let time_updated: Option<i64> = row.get(11)?;
    let wait_started_ms: Option<i64> = row.get(12)?;
    let wait_until_ms: Option<i64> = row.get(13)?;

    // `done`/`total` are derived from `criteria` and `status`, never stored:
    // evidence ids are opaque handles with no per-criterion attribution, so a
    // goal counts as fully done only once its row is accepted `done` (the same
    // rule as `escape_runtime::goal_store::snapshot`). They are always integers.
    let criteria = string_array(criteria.as_deref(), "goal criteria")?;
    let total = u32::try_from(criteria.as_array().map_or(0, Vec::len)).unwrap_or(u32::MAX);
    let done = if status == "done" { total } else { 0 };

    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(id));
    map.insert("rootID".to_owned(), Value::String(root_id));
    map.insert("objective".to_owned(), Value::String(objective));
    map.insert("criteria".to_owned(), criteria);
    map.insert("done".to_owned(), json!(done));
    map.insert("total".to_owned(), json!(total));
    map.insert("status".to_owned(), Value::String(status));
    map.insert("rounds".to_owned(), json!(rounds.unwrap_or(0)));
    map.insert("stalls".to_owned(), json!(stalls.unwrap_or(0)));
    if let Some(last_progress) = last_progress {
        map.insert("lastProgress".to_owned(), json!(last_progress));
    }
    map.insert(
        "evidence".to_owned(),
        string_array(evidence.as_deref(), "goal evidence")?,
    );
    if let Some(model) = model {
        map.insert("model".to_owned(), Value::String(model));
    }
    if let Some(wait_started_ms) = wait_started_ms {
        map.insert("waitStartedMs".to_owned(), json!(wait_started_ms));
    }
    if let Some(wait_until_ms) = wait_until_ms {
        map.insert("waitUntilMs".to_owned(), json!(wait_until_ms));
    }
    map.insert(
        "time".to_owned(),
        json!({
            "created": time_created.unwrap_or(0),
            "updated": time_updated.unwrap_or(0),
        }),
    );
    Ok(Value::Object(map))
}

fn encode_list(items: &[String]) -> Result<String, StoreError> {
    Ok(serde_json::to_string(items)?)
}

fn string_array(raw: Option<&str>, label: &str) -> Result<Value, StoreError> {
    let Some(raw) = raw else {
        return Ok(Value::Array(Vec::new()));
    };
    let items: Vec<String> = serde_json::from_str(raw)
        .map_err(|error| StoreError::Corrupt(format!("{label} are invalid: {error}")))?;
    Ok(Value::Array(items.into_iter().map(Value::String).collect()))
}

/// Maps the partial unique index violation on `goal_active_root` to a typed
/// conflict while leaving other constraint failures as SQL errors.
fn map_goal_conflict(error: rusqlite::Error) -> StoreError {
    let text = error.to_string();
    if text.contains("goal_active_root") || text.contains("UNIQUE constraint failed: goal") {
        StoreError::Conflict("an active goal already exists for this root".to_owned())
    } else {
        StoreError::Sqlite(error)
    }
}
