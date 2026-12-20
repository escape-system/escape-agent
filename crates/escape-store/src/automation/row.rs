//! Row decoding helpers for `automation` and `automation_run`.

use escape_types::{
    AutomationAction, AutomationEventPosition, AutomationId, AutomationOutcome, AutomationRunCause,
    AutomationRunRecord, AutomationStatus, AutomationTrigger, MessageId, ProjectId, SessionId,
};
use rusqlite::Row;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::model::AutomationRow;
use crate::db;
use crate::error::StoreError;

pub(super) fn decode_automation_row(row: &Row<'_>) -> Result<AutomationRow, StoreError> {
    let id: String = row.get(0)?;
    let project_id: String = row.get(1)?;
    let session_id: Option<String> = row.get(2)?;
    let directory: String = row.get(3)?;
    let name: String = row.get(4)?;
    let trigger_raw: String = row.get(5)?;
    let tz: String = row.get(6)?;
    let action_raw: String = row.get(7)?;
    let status_raw: String = row.get(8)?;
    let next_due_at: Option<i64> = row.get(9)?;
    let expires_at: Option<i64> = row.get(10)?;
    let run_count_raw: i64 = row.get(11)?;
    let failures_raw: i64 = row.get(12)?;
    let last_run_at: Option<i64> = row.get(13)?;
    let last_message_id: Option<String> = row.get(14)?;
    let last_outcome_raw: Option<String> = row.get(15)?;
    let last_output: Option<String> = row.get(16)?;
    let retry_at: Option<i64> = row.get(17)?;
    let state_raw: Option<String> = row.get(18)?;
    let event_pos_raw: Option<String> = row.get(19)?;
    let time_created: i64 = row.get(20)?;
    let time_updated: i64 = row.get(21)?;

    let trigger: AutomationTrigger = decode_typed(&trigger_raw, &id, "trigger")?;
    let action: AutomationAction = decode_typed(&action_raw, &id, "action")?;
    let status: AutomationStatus = status_raw.parse().map_err(|_| {
        StoreError::Corrupt(format!("automation {id} has unknown status {status_raw:?}"))
    })?;
    let last_outcome = last_outcome_raw
        .map(|raw| {
            raw.parse::<AutomationOutcome>().map_err(|_| {
                StoreError::Corrupt(format!("automation {id} has unknown outcome {raw:?}"))
            })
        })
        .transpose()?;
    let run_count = parse_non_negative_u64(run_count_raw, &id, "run_count")?;
    let failures = parse_non_negative_u64(failures_raw, &id, "failures")?;
    let state: Option<Value> = state_raw.as_deref().map(db::decode_json).transpose()?;
    let event_position: Option<AutomationEventPosition> = event_pos_raw
        .as_deref()
        .map(|raw| decode_typed(raw, &id, "event_position"))
        .transpose()?;

    Ok(AutomationRow {
        id: AutomationId::from_wire(id),
        project_id: ProjectId::from_wire(project_id),
        session_id: session_id.map(SessionId::from_wire),
        directory,
        name,
        trigger,
        tz,
        action,
        status,
        next_due_at,
        expires_at,
        run_count,
        failures,
        last_run_at,
        last_message_id: last_message_id.map(MessageId::from_wire),
        last_outcome,
        last_output,
        retry_at,
        state,
        event_position,
        time_created,
        time_updated,
    })
}

pub(super) fn decode_automation_run_row(row: &Row<'_>) -> Result<AutomationRunRecord, StoreError> {
    let id: String = row.get(0)?;
    let automation_id: String = row.get(1)?;
    let cause_raw: String = row.get(2)?;
    let started_at: i64 = row.get(3)?;
    let finished_at: Option<i64> = row.get(4)?;
    let duration_ms: Option<i64> = row.get(5)?;
    let outcome_raw: String = row.get(6)?;
    let output: Option<String> = row.get(7)?;
    let session_id: Option<String> = row.get(8)?;
    let message_id: Option<String> = row.get(9)?;
    let job_id: Option<String> = row.get(10)?;

    let cause: AutomationRunCause = cause_raw.parse().map_err(|_| {
        StoreError::Corrupt(format!(
            "automation_run {id} has unknown cause {cause_raw:?}"
        ))
    })?;
    let outcome: AutomationOutcome = outcome_raw.parse().map_err(|_| {
        StoreError::Corrupt(format!(
            "automation_run {id} has unknown outcome {outcome_raw:?}"
        ))
    })?;

    Ok(AutomationRunRecord {
        id,
        automation_id: AutomationId::from_wire(automation_id),
        cause,
        started_at,
        finished_at,
        duration_ms,
        outcome,
        output,
        session_id: session_id.map(SessionId::from_wire),
        message_id: message_id.map(MessageId::from_wire),
        job_id,
    })
}

fn decode_typed<T: DeserializeOwned>(raw: &str, id: &str, field: &str) -> Result<T, StoreError> {
    serde_json::from_str(raw).map_err(|error| {
        StoreError::Corrupt(format!("automation {id} has invalid {field}: {error}"))
    })
}

fn parse_non_negative_u64(value: i64, id: &str, field: &str) -> Result<u64, StoreError> {
    u64::try_from(value)
        .map_err(|_| StoreError::Corrupt(format!("automation {id} has negative {field}: {value}")))
}
