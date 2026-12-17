//! Mission-aware projections for durable session events
//! (`docs/34-mission-runtime.md` §5.1, §7.3).
//!
//! These run inside the same transaction as `append_event`: they upsert the
//! 0019/0020 projection rows, resolve the mission id from the payload or the
//! session root's active mission, and mirror the event into `mission_event`
//! with a dense per-mission seq.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::db;
use crate::error::StoreError;
use crate::mission::{EventMeta, mirror_event_in_tx, resolve_mission_id};

use super::project::field;

pub(super) fn project_verification_queued(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    project_verification_progress(
        transaction,
        event_id,
        "verification.queued",
        data,
        created,
        "queued",
    )
}

pub(super) fn project_verification_started(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    project_verification_progress(
        transaction,
        event_id,
        "verification.started",
        data,
        created,
        "running",
    )
}

fn project_verification_progress(
    transaction: &Transaction<'_>,
    event_id: &str,
    kind: &str,
    data: &Value,
    created: i64,
    status: &str,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(id), Some(repo_root), Some(snapshot_hash), Some(scope)) = (
        field(data, "sessionID"),
        field(data, "id"),
        field(data, "repoRoot"),
        field(data, "snapshotHash"),
        field(data, "scope"),
    ) else {
        return Ok(());
    };
    let paths_json = match data.get("paths") {
        Some(Value::Null) | None => None,
        Some(paths) => Some(db::encode_json(paths)?),
    };
    let mission_id = resolve_mission_id(transaction, field(data, "missionID"), session_id)?;
    let existing_command: Option<String> = transaction
        .query_row(
            "SELECT command FROM verification_record WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let command = existing_command.unwrap_or_default();
    transaction.execute(
        "INSERT INTO verification_record
            (id, created, session_id, actor_agent, repo_root, snapshot_hash, scope, paths_json,
             command, recipe_id, job_id, tool_call_id, source, status, exit_code, duration_ms,
             failure_signature, event_id, mission_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, 'recipe', ?12,
                 NULL, NULL, NULL, ?13, ?14)
         ON CONFLICT(id) DO UPDATE SET
            created = excluded.created,
            session_id = excluded.session_id,
            repo_root = excluded.repo_root,
            snapshot_hash = excluded.snapshot_hash,
            scope = excluded.scope,
            paths_json = excluded.paths_json,
            recipe_id = excluded.recipe_id,
            job_id = excluded.job_id,
            source = excluded.source,
            status = excluded.status,
            event_id = excluded.event_id,
            mission_id = COALESCE(excluded.mission_id, verification_record.mission_id)",
        params![
            id,
            created,
            session_id,
            field(data, "actorAgent"),
            repo_root,
            snapshot_hash,
            scope,
            paths_json,
            command,
            field(data, "recipeID"),
            field(data, "jobID"),
            status,
            event_id,
            &mission_id
        ],
    )?;
    if let Some(mission_id) = mission_id.as_deref() {
        mirror_event_in_tx(
            transaction,
            mission_id,
            event_id,
            kind,
            created,
            data,
            EventMeta {
                session_id: Some(session_id),
                repo_root: Some(repo_root),
                snapshot_hash: Some(snapshot_hash),
                ..EventMeta::default()
            },
        )?;
    }
    Ok(())
}

pub(super) fn project_verification_recorded(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let (
        Some(session_id),
        Some(id),
        Some(repo_root),
        Some(snapshot_hash),
        Some(scope),
        Some(command),
        Some(source),
        Some(status),
    ) = (
        field(data, "sessionID"),
        field(data, "id"),
        field(data, "repoRoot"),
        field(data, "snapshotHash"),
        field(data, "scope"),
        field(data, "command"),
        field(data, "source"),
        field(data, "status"),
    )
    else {
        return Ok(());
    };
    let paths_json = match data.get("paths") {
        Some(Value::Null) | None => None,
        Some(paths) => Some(db::encode_json(paths)?),
    };
    let exit_code = data.get("exitCode").and_then(Value::as_i64);
    let duration_ms = data.get("durationMs").and_then(Value::as_i64);
    let mission_id = resolve_mission_id(transaction, field(data, "missionID"), session_id)?;
    transaction.execute(
        "INSERT OR REPLACE INTO verification_record
            (id, created, session_id, actor_agent, repo_root, snapshot_hash, scope, paths_json,
             command, recipe_id, job_id, tool_call_id, source, status, exit_code, duration_ms,
             failure_signature, event_id, mission_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19)",
        params![
            id,
            created,
            session_id,
            field(data, "actorAgent"),
            repo_root,
            snapshot_hash,
            scope,
            paths_json,
            command,
            field(data, "recipeID"),
            field(data, "jobID"),
            field(data, "toolCallID"),
            source,
            status,
            exit_code,
            duration_ms,
            field(data, "failureSignature"),
            event_id,
            &mission_id
        ],
    )?;
    if let Some(mission_id) = mission_id.as_deref() {
        mirror_event_in_tx(
            transaction,
            mission_id,
            event_id,
            "verification.recorded",
            created,
            data,
            EventMeta {
                session_id: Some(session_id),
                repo_root: Some(repo_root),
                snapshot_hash: Some(snapshot_hash),
                ..EventMeta::default()
            },
        )?;
    }
    Ok(())
}

pub(super) fn project_verification_nudge(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(repo_root), Some(snapshot_hash), Some(blocker_key)) = (
        field(data, "sessionID"),
        field(data, "repoRoot"),
        field(data, "snapshotHash"),
        field(data, "blockerKey"),
    ) else {
        return Ok(());
    };
    let count = data.get("count").and_then(Value::as_i64).unwrap_or(0);
    transaction.execute(
        "INSERT INTO verify_nudge
            (session_id, repo_root, snapshot_hash, blocker_key, count, first_at, last_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
         ON CONFLICT(session_id, repo_root, snapshot_hash, blocker_key)
         DO UPDATE SET count = excluded.count, last_at = excluded.last_at",
        params![
            session_id,
            repo_root,
            snapshot_hash,
            blocker_key,
            count,
            created
        ],
    )?;
    if let Some(mission_id) = resolve_mission_id(transaction, field(data, "missionID"), session_id)?
    {
        mirror_event_in_tx(
            transaction,
            &mission_id,
            event_id,
            "verification.nudge",
            created,
            data,
            EventMeta {
                session_id: Some(session_id),
                repo_root: Some(repo_root),
                snapshot_hash: Some(snapshot_hash),
                ..EventMeta::default()
            },
        )?;
    }
    Ok(())
}

pub(super) fn project_checkpoint_created(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(checkpoint_id), Some(trigger), Some(state)) = (
        field(data, "sessionID"),
        field(data, "checkpointID"),
        field(data, "trigger"),
        data.get("state"),
    ) else {
        return Ok(());
    };
    let mission_id = resolve_mission_id(transaction, field(data, "missionID"), session_id)?;
    let stored_mission_id = mission_id.as_deref().unwrap_or(session_id);
    let step = data.get("step").and_then(Value::as_i64);
    let state_json = db::encode_json(state)?;
    transaction.execute(
        "INSERT OR REPLACE INTO mission_checkpoint
            (id, mission_id, session_id, trigger, step, state_json, created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            checkpoint_id,
            stored_mission_id,
            session_id,
            trigger,
            step,
            state_json,
            created
        ],
    )?;
    if let Some(mission_id) = mission_id.as_deref() {
        mirror_event_in_tx(
            transaction,
            mission_id,
            event_id,
            "checkpoint.created",
            created,
            data,
            EventMeta {
                session_id: Some(session_id),
                ..EventMeta::default()
            },
        )?;
    }
    Ok(())
}

pub(super) fn project_mutation_recorded(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(tool), Some(action), Some(repo_root), Some(snapshot_hash)) = (
        field(data, "sessionID"),
        field(data, "tool"),
        field(data, "action"),
        field(data, "repoRoot"),
        field(data, "snapshotHash"),
    ) else {
        return Ok(());
    };
    let mission_id = resolve_mission_id(transaction, field(data, "missionID"), session_id)?;
    let stored_mission_id = mission_id.as_deref().unwrap_or(session_id);
    let actor_session_id = field(data, "actorSessionID").unwrap_or(session_id);
    let tool_call_id = field(data, "toolCallID").unwrap_or("");
    let files_json = match data.get("files") {
        Some(files @ Value::Array(_)) => db::encode_json(files)?,
        _ => "[]".to_owned(),
    };
    transaction.execute(
        "INSERT OR REPLACE INTO mutation_record
            (event_id, mission_id, session_id, actor_session_id, tool_call_id, tool, action,
             repo_root, snapshot_hash, files_json, created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            event_id,
            stored_mission_id,
            session_id,
            actor_session_id,
            tool_call_id,
            tool,
            action,
            repo_root,
            snapshot_hash,
            files_json,
            created
        ],
    )?;
    if let Some(mission_id) = mission_id.as_deref() {
        mirror_event_in_tx(
            transaction,
            mission_id,
            event_id,
            "mutation.recorded",
            created,
            data,
            EventMeta {
                session_id: Some(session_id),
                actor_session_id: Some(actor_session_id),
                repo_root: Some(repo_root),
                snapshot_hash: Some(snapshot_hash),
            },
        )?;
    }
    Ok(())
}

pub(super) fn project_policy_denied(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let (
        Some(session_id),
        Some(action),
        Some(resource),
        Some(reason_code),
        Some(source),
        Some(message),
    ) = (
        field(data, "sessionID"),
        field(data, "action"),
        field(data, "resource"),
        field(data, "reasonCode"),
        field(data, "source"),
        field(data, "message"),
    )
    else {
        return Ok(());
    };
    let mission_id = resolve_mission_id(transaction, field(data, "missionID"), session_id)?;
    let alternative_json = match data.get("alternative") {
        Some(Value::Null) | None => None,
        Some(value) => Some(db::encode_json(value)?),
    };
    transaction.execute(
        "INSERT OR REPLACE INTO policy_denied
            (id, mission_id, session_id, actor_agent, tool_call_id, tool, action, resource,
             reason_code, alternative_json, source, message, created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            event_id,
            mission_id.as_deref(),
            session_id,
            field(data, "actorAgent"),
            field(data, "toolCallID"),
            field(data, "tool"),
            action,
            resource,
            reason_code,
            alternative_json,
            source,
            message,
            created
        ],
    )?;
    if let Some(mission_id) = mission_id.as_deref() {
        mirror_event_in_tx(
            transaction,
            mission_id,
            event_id,
            "policy.denied",
            created,
            data,
            EventMeta {
                session_id: Some(session_id),
                actor_session_id: field(data, "actorSessionID"),
                ..EventMeta::default()
            },
        )?;
    }
    Ok(())
}
