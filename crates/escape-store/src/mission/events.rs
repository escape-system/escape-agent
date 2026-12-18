//! Mission-event append and kind projections (`docs/34-mission-runtime.md` §5.1, §7.3).

use escape_types::MissionStatus;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::db;
use crate::error::StoreError;

use super::next_mission_seq;
use super::repo::parse_status;
use super::types::NewMissionEvent;

/// Appends one mission event inside an existing transaction and applies its
/// kind projection. Returns the assigned dense seq.
pub(crate) fn append_event_tx(
    transaction: &Transaction<'_>,
    mission_id: &str,
    event: &NewMissionEvent,
) -> Result<i64, StoreError> {
    ensure_non_empty(&event.id, "mission event id")?;
    ensure_non_empty(&event.kind, "mission event kind")?;
    let duplicate: Option<i64> = transaction
        .query_row(
            "SELECT 1 FROM mission_event WHERE id = ?1",
            [&event.id],
            |row| row.get(0),
        )
        .optional()?;
    if duplicate.is_some() {
        return Err(StoreError::Conflict(format!(
            "mission event {} already exists",
            event.id
        )));
    }
    let seq = next_mission_seq(transaction, mission_id)?;
    let data_json = db::encode_json(&event.data)?;
    transaction.execute(
        "INSERT INTO mission_event
            (id, mission_id, seq, created, kind, session_id, actor_session_id, repo_root,
             snapshot_hash, data_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            &event.id,
            mission_id,
            seq,
            event.created,
            &event.kind,
            &event.session_id,
            &event.actor_session_id,
            &event.repo_root,
            &event.snapshot_hash,
            &data_json
        ],
    )?;
    project_mission_event(
        transaction,
        mission_id,
        &event.kind,
        event.created,
        &event.data,
    )?;
    Ok(seq)
}

fn project_mission_event(
    transaction: &Transaction<'_>,
    mission_id: &str,
    kind: &str,
    created: i64,
    data: &Value,
) -> Result<(), StoreError> {
    match kind {
        "mission.created" => project_mission_created(transaction, mission_id, created, data),
        "mission.status.changed" => {
            let Some(to) = field(data, "to") else {
                return Ok(());
            };
            let status = parse_status(to)?;
            transaction.execute(
                "UPDATE mission
                 SET status = ?2, version = version + 1, updated = max(updated, ?3)
                 WHERE id = ?1",
                params![mission_id, status.as_str(), created],
            )?;
            Ok(())
        }
        "mission.goal.updated" => {
            let Some(objective) = field(data, "objective") else {
                return Ok(());
            };
            update_mission_json_text(transaction, mission_id, "objective", objective, created)
        }
        "mission.constraints.updated" => {
            let Some(value) = field_json(data, "constraints")? else {
                return Ok(());
            };
            update_mission_json_text(transaction, mission_id, "constraints_json", &value, created)
        }
        "mission.capability.updated" => {
            let Some(value) = field_json(data, "capabilityProfile")? else {
                return Ok(());
            };
            update_mission_json_text(
                transaction,
                mission_id,
                "capability_profile_json",
                &value,
                created,
            )
        }
        "mission.budget.updated" => {
            let Some(value) = field_json(data, "budget")? else {
                return Ok(());
            };
            update_mission_json_text(transaction, mission_id, "budget_json", &value, created)
        }
        _ => Ok(()),
    }
}

fn update_mission_json_text(
    transaction: &Transaction<'_>,
    mission_id: &str,
    column: &str,
    value: &str,
    created: i64,
) -> Result<(), StoreError> {
    transaction.execute(
        &format!(
            "UPDATE mission SET {column} = ?2, version = version + 1,
             updated = max(updated, ?3) WHERE id = ?1"
        ),
        params![mission_id, value, created],
    )?;
    Ok(())
}

fn project_mission_created(
    transaction: &Transaction<'_>,
    mission_id: &str,
    created: i64,
    data: &Value,
) -> Result<(), StoreError> {
    let Some(root_session_id) = field(data, "rootSessionID") else {
        return Ok(());
    };
    let status = match field(data, "status") {
        Some(value) => parse_status(value)?,
        None => MissionStatus::Active,
    };
    let objective = field(data, "objective").unwrap_or("");
    let parent_mission_id = field(data, "parentMissionID");
    let constraints_json = json_text_or(data, "constraints", "[]")?;
    let capability_profile_json =
        json_text_or(data, "capabilityProfile", r#"{"version":1,"grants":[]}"#)?;
    let budget_json = json_text_or(data, "budget", "{}")?;
    transaction.execute(
        "INSERT INTO mission
            (id, root_session_id, parent_mission_id, status, objective, constraints_json,
             capability_profile_json, budget_json, inbox_watermark, outbox_watermark,
             created, updated, version)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL, ?9, ?9, 1)
         ON CONFLICT(id) DO UPDATE SET
            root_session_id = excluded.root_session_id,
            parent_mission_id = excluded.parent_mission_id,
            status = excluded.status,
            objective = excluded.objective,
            constraints_json = excluded.constraints_json,
            capability_profile_json = excluded.capability_profile_json,
            budget_json = excluded.budget_json,
            updated = max(mission.updated, excluded.updated),
            version = mission.version + 1",
        params![
            mission_id,
            root_session_id,
            parent_mission_id,
            status.as_str(),
            objective,
            constraints_json,
            capability_profile_json,
            budget_json,
            created
        ],
    )?;
    Ok(())
}

fn field<'a>(data: &'a Value, name: &str) -> Option<&'a str> {
    data.get(name).and_then(Value::as_str)
}

fn field_json(data: &Value, name: &str) -> Result<Option<String>, StoreError> {
    match data.get(name) {
        Some(Value::Null) | None => Ok(None),
        Some(value) => db::encode_json(value).map(Some),
    }
}

fn json_text_or(data: &Value, name: &str, fallback: &str) -> Result<String, StoreError> {
    match data.get(name) {
        Some(value) if !value.is_null() => db::encode_json(value),
        _ => Ok(fallback.to_owned()),
    }
}

fn ensure_non_empty(value: &str, label: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label} must not be empty")));
    }
    Ok(())
}
