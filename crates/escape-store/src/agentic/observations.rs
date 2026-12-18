use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Map, Value, json};

use crate::db::{Store, in_tx};
use crate::error::StoreError;

use super::types::NewObservation;

const OBSERVATION_COLUMNS: &str = "id, root_id, session_id, tool_call_id, tool, why, expect_s, \
intervene_s, started, settled, state, outcome, parent_call, synthetic";

impl Store {
    /// Records an unsettled observation strip in state `running`.
    pub async fn record_observation(&self, new: NewObservation) -> Result<(), StoreError> {
        if new.tool.trim().is_empty() {
            return Err(StoreError::Invalid(
                "observation tool must not be empty".to_owned(),
            ));
        }
        let NewObservation {
            id,
            root_id,
            session_id,
            tool_call_id,
            tool,
            why,
            expect_s,
            intervene_s,
            started,
            parent_call,
            synthetic,
        } = new;
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let duplicate: Option<i64> = transaction
                    .query_row("SELECT 1 FROM observation WHERE id = ?1", [&id], |row| {
                        row.get(0)
                    })
                    .optional()?;
                if duplicate.is_some() {
                    return Err(StoreError::Conflict(format!(
                        "observation {id} already exists"
                    )));
                }
                transaction.execute(
                    "INSERT INTO observation
                        (id, root_id, session_id, tool_call_id, tool, why, expect_s,
                         intervene_s, started, parent_call, synthetic, state)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'running')",
                    params![
                        &id,
                        &root_id,
                        &session_id,
                        &tool_call_id,
                        &tool,
                        &why,
                        i64::from(expect_s),
                        i64::from(intervene_s),
                        started,
                        &parent_call,
                        i64::from(synthetic),
                    ],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Records an already-settled observation strip in one transaction.
    pub async fn record_settled_observation(
        &self,
        new: NewObservation,
        state: &str,
        outcome: Option<&str>,
        settled: i64,
    ) -> Result<(), StoreError> {
        if new.tool.trim().is_empty() {
            return Err(StoreError::Invalid(
                "observation tool must not be empty".to_owned(),
            ));
        }
        if state.trim().is_empty() {
            return Err(StoreError::Invalid(
                "observation state must not be empty".to_owned(),
            ));
        }
        let NewObservation {
            id,
            root_id,
            session_id,
            tool_call_id,
            tool,
            why,
            expect_s,
            intervene_s,
            started,
            parent_call,
            synthetic,
        } = new;
        let state = state.to_owned();
        let outcome = outcome.map(str::to_owned);
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let duplicate: Option<i64> = transaction
                    .query_row("SELECT 1 FROM observation WHERE id = ?1", [&id], |row| {
                        row.get(0)
                    })
                    .optional()?;
                if duplicate.is_some() {
                    return Err(StoreError::Conflict(format!(
                        "observation {id} already exists"
                    )));
                }
                transaction.execute(
                    "INSERT INTO observation
                        (id, root_id, session_id, tool_call_id, tool, why, expect_s,
                         intervene_s, started, settled, parent_call, synthetic, state, outcome)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        &id,
                        &root_id,
                        &session_id,
                        &tool_call_id,
                        &tool,
                        &why,
                        i64::from(expect_s),
                        i64::from(intervene_s),
                        started,
                        settled,
                        &parent_call,
                        i64::from(synthetic),
                        &state,
                        &outcome,
                    ],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Settles an observation once. Returns `false` for unknown or
    /// already-settled ids.
    pub async fn settle_observation(
        &self,
        id: &str,
        state: &str,
        outcome: Option<&str>,
        settled: i64,
    ) -> Result<bool, StoreError> {
        if state.trim().is_empty() {
            return Err(StoreError::Invalid(
                "observation state must not be empty".to_owned(),
            ));
        }
        let id = id.to_owned();
        let state = state.to_owned();
        let outcome = outcome.map(str::to_owned);
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let changed = transaction.execute(
                    "UPDATE observation SET state = ?2, outcome = ?3, settled = ?4
                     WHERE id = ?1 AND settled IS NULL",
                    params![&id, &state, &outcome, settled],
                )?;
                Ok(changed > 0)
            })
        })
        .await
    }

    /// Lists observation strips for a root, newest first.
    ///
    /// Additive to `docs/19`: the observer and UI need to read strips back, and
    /// it makes the documented wire shape reachable.
    pub async fn list_observations(
        &self,
        root_id: &str,
        limit: usize,
    ) -> Result<Vec<Value>, StoreError> {
        let limit = if limit == 0 { 50 } else { limit.min(500) };
        let root_id = root_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {OBSERVATION_COLUMNS} FROM observation WHERE root_id = ?1
                 ORDER BY started DESC, id DESC LIMIT ?2"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows =
                statement.query(params![&root_id, i64::try_from(limit).unwrap_or(i64::MAX)])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(observation_value(row)?);
            }
            Ok(items)
        })
        .await
    }
}

fn observation_value(row: &Row<'_>) -> Result<Value, StoreError> {
    let id: String = row.get(0)?;
    let root_id: Option<String> = row.get(1)?;
    let session_id: Option<String> = row.get(2)?;
    let tool_call_id: Option<String> = row.get(3)?;
    let tool: Option<String> = row.get(4)?;
    let why: Option<String> = row.get(5)?;
    let expect_s: Option<i64> = row.get(6)?;
    let intervene_s: Option<i64> = row.get(7)?;
    let started: Option<i64> = row.get(8)?;
    let settled: Option<i64> = row.get(9)?;
    let state: Option<String> = row.get(10)?;
    let outcome: Option<String> = row.get(11)?;
    let parent_call: Option<String> = row.get(12)?;
    let synthetic: Option<i64> = row.get(13)?;

    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(id));
    map.insert(
        "rootID".to_owned(),
        Value::String(root_id.unwrap_or_default()),
    );
    map.insert(
        "sessionID".to_owned(),
        Value::String(session_id.unwrap_or_default()),
    );
    map.insert(
        "toolCallID".to_owned(),
        Value::String(tool_call_id.unwrap_or_default()),
    );
    map.insert("tool".to_owned(), Value::String(tool.unwrap_or_default()));
    map.insert("why".to_owned(), Value::String(why.unwrap_or_default()));
    map.insert(
        "expectSeconds".to_owned(),
        json!(u32::try_from(expect_s.unwrap_or(0)).unwrap_or_default()),
    );
    map.insert(
        "interveneSeconds".to_owned(),
        json!(u32::try_from(intervene_s.unwrap_or(0)).unwrap_or_default()),
    );
    map.insert("started".to_owned(), json!(started.unwrap_or(0)));
    if let Some(settled) = settled {
        map.insert("settled".to_owned(), json!(settled));
    }
    map.insert(
        "state".to_owned(),
        Value::String(state.unwrap_or_else(|| "running".to_owned())),
    );
    if let Some(outcome) = outcome {
        map.insert("outcome".to_owned(), Value::String(outcome));
    }
    if let Some(parent_call) = parent_call {
        map.insert("parentCall".to_owned(), Value::String(parent_call));
    }
    map.insert(
        "synthetic".to_owned(),
        Value::Bool(synthetic.unwrap_or(0) != 0),
    );
    Ok(Value::Object(map))
}
