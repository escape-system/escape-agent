use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Map, Value, json};

use crate::db::{Store, in_tx};
use crate::error::StoreError;

use super::types::NewRepair;

const REPAIR_COLUMNS: &str =
    "id, root_id, target_id, kind, reason, args_hash, attempt, time_created";

impl Store {
    /// Records one observer repair attempt.
    pub async fn record_repair(&self, new: NewRepair) -> Result<(), StoreError> {
        if new.kind.trim().is_empty() {
            return Err(StoreError::Invalid(
                "repair kind must not be empty".to_owned(),
            ));
        }
        let NewRepair {
            id,
            root_id,
            target_id,
            kind,
            reason,
            args_hash,
            attempt,
            time_created,
        } = new;
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let duplicate: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM observer_repair WHERE id = ?1",
                        [&id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if duplicate.is_some() {
                    return Err(StoreError::Conflict(format!("repair {id} already exists")));
                }
                transaction.execute(
                    "INSERT INTO observer_repair
                        (id, root_id, target_id, kind, reason, args_hash, attempt, time_created)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        &id,
                        &root_id,
                        &target_id,
                        &kind,
                        &reason,
                        &args_hash,
                        i64::from(attempt),
                        time_created,
                    ],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Lists observer repairs for a root, newest first.
    pub async fn list_repairs(
        &self,
        root_id: &str,
        limit: usize,
    ) -> Result<Vec<Value>, StoreError> {
        let limit = if limit == 0 { 50 } else { limit.min(500) };
        let root_id = root_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {REPAIR_COLUMNS} FROM observer_repair WHERE root_id = ?1
                 ORDER BY time_created DESC, id DESC LIMIT ?2"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows =
                statement.query(params![&root_id, i64::try_from(limit).unwrap_or(i64::MAX)])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(repair_value(row)?);
            }
            Ok(items)
        })
        .await
    }
}

fn repair_value(row: &Row<'_>) -> Result<Value, StoreError> {
    let id: String = row.get(0)?;
    let root_id: Option<String> = row.get(1)?;
    let target_id: Option<String> = row.get(2)?;
    let kind: Option<String> = row.get(3)?;
    let reason: Option<String> = row.get(4)?;
    let args_hash: Option<String> = row.get(5)?;
    let attempt: Option<i64> = row.get(6)?;
    let time_created: Option<i64> = row.get(7)?;

    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(id));
    map.insert(
        "rootID".to_owned(),
        Value::String(root_id.unwrap_or_default()),
    );
    map.insert(
        "targetID".to_owned(),
        Value::String(target_id.unwrap_or_default()),
    );
    map.insert("kind".to_owned(), Value::String(kind.unwrap_or_default()));
    map.insert(
        "reason".to_owned(),
        Value::String(reason.unwrap_or_default()),
    );
    map.insert(
        "argsHash".to_owned(),
        Value::String(args_hash.unwrap_or_default()),
    );
    map.insert("attempt".to_owned(), json!(attempt.unwrap_or(0)));
    map.insert(
        "time".to_owned(),
        json!({ "created": time_created.unwrap_or(0) }),
    );
    Ok(Value::Object(map))
}
