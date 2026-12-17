use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use crate::db;
use crate::error::StoreError;
use crate::project::ensure_project;
use crate::session::{delete_tree, parent_position};

use super::project_inbox::{
    project_delivery_changed, project_inbox_cancelled, project_inbox_delivered,
    project_inbox_enqueued,
};
use super::project_mission::{
    project_checkpoint_created, project_mutation_recorded, project_policy_denied,
    project_verification_nudge, project_verification_queued, project_verification_recorded,
    project_verification_started,
};

pub(super) fn project(
    transaction: &Transaction<'_>,
    event_id: &str,
    kind: &str,
    seq: i64,
    created: i64,
    data: &Value,
) -> Result<(), StoreError> {
    match kind {
        "session.created" => project_created(transaction, data, created),
        "session.renamed" => update_text(transaction, data, created, "title", "title"),
        "session.agent.selected" => update_text(transaction, data, created, "agent", "agent"),
        "session.model.selected" => update_json(transaction, data, created, "model", "model"),
        // A fallback rewrites the session's model to the model that actually
        // served the turn, mirroring `session.model.selected`.
        "session.model.fallback" => update_json(transaction, data, created, "model", "to"),
        "session.metadata.updated" => {
            update_json(transaction, data, created, "metadata", "metadata")
        }
        "session.permissions" => {
            update_json(transaction, data, created, "permission", "permissions")
        }
        "session.moved" => project_moved(transaction, data, created),
        "session.viewed" => project_viewed(transaction, data),
        "session.archived" => project_archived(transaction, data, created, true),
        "session.unarchived" => project_archived(transaction, data, created, false),
        "session.deleted" => project_deleted(transaction, data),
        "session.inbox.enqueued" => project_inbox_enqueued(transaction, data, seq, created),
        "session.inbox.delivered" => project_inbox_delivered(transaction, data, seq, created),
        "session.inbox.cancelled" => project_inbox_cancelled(transaction, data),
        "session.inbox.delivery.changed" => project_delivery_changed(transaction, data),
        "session.synthetic" => project_synthetic(transaction, event_id, data, seq, created),
        "session.message.content.updated" => project_content_updated(transaction, data, created),
        "verification.queued" => project_verification_queued(transaction, event_id, data, created),
        "verification.started" => {
            project_verification_started(transaction, event_id, data, created)
        }
        "verification.recorded" => {
            project_verification_recorded(transaction, event_id, data, created)
        }
        "verification.nudge" => project_verification_nudge(transaction, event_id, data, created),
        "checkpoint.created" => project_checkpoint_created(transaction, event_id, data, created),
        "mutation.recorded" => project_mutation_recorded(transaction, event_id, data, created),
        "policy.denied" => project_policy_denied(transaction, event_id, data, created),
        _ => Ok(()),
    }
}

pub(super) fn session_of(data: &Value) -> Option<&str> {
    data.get("sessionID").and_then(Value::as_str)
}

pub(super) fn field<'a>(data: &'a Value, name: &str) -> Option<&'a str> {
    data.get(name).and_then(Value::as_str)
}

fn project_created(
    transaction: &Transaction<'_>,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let Some(session_id) = field(data, "sessionID") else {
        return Ok(());
    };
    let Some(project_id) = field(data, "projectID") else {
        return Ok(());
    };
    let directory = data
        .get("location")
        .and_then(|location| location.get("directory"))
        .and_then(Value::as_str)
        .or_else(|| field(data, "directory"));
    ensure_project(
        transaction,
        project_id,
        directory.unwrap_or_default(),
        created,
    )?;

    let parent_id = field(data, "parentID");
    let (root_id, depth) = match parent_id {
        Some(parent) => match parent_position(transaction, parent)? {
            Some((root_id, depth)) => (root_id.unwrap_or_else(|| parent.to_owned()), depth + 1),
            None => (session_id.to_owned(), 0),
        },
        None => (session_id.to_owned(), 0),
    };
    let model = db::encode_json_opt(data.get("model"))?;
    let metadata = db::encode_json_opt(data.get("metadata"))?;
    let permission = db::encode_json_opt(data.get("permissions"))?;

    transaction.execute(
        "INSERT OR IGNORE INTO session_v2
            (id, project_id, parent_id, root_id, depth, directory, path, title, agent,
             model, metadata, permission, time_created, time_updated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
        params![
            session_id,
            project_id,
            parent_id,
            root_id,
            depth,
            directory,
            field(data, "subpath"),
            field(data, "title"),
            field(data, "agent"),
            model.as_deref(),
            metadata.as_deref(),
            permission.as_deref(),
            created,
        ],
    )?;
    if transaction.changes() > 0
        && let Some(parent) = parent_id
    {
        transaction.execute(
            "UPDATE session_v2 SET child_count = child_count + 1 WHERE id = ?1",
            [parent],
        )?;
    }
    Ok(())
}

fn update_text(
    transaction: &Transaction<'_>,
    data: &Value,
    created: i64,
    column: &str,
    property: &str,
) -> Result<(), StoreError> {
    let Some(session_id) = session_of(data) else {
        return Ok(());
    };
    let Some(value) = field(data, property) else {
        return Ok(());
    };
    transaction.execute(
        &format!(
            "UPDATE session_v2 SET {column} = ?2, time_updated = max(coalesce(time_updated, 0), ?3)
             WHERE id = ?1"
        ),
        params![session_id, value, created],
    )?;
    Ok(())
}

fn update_json(
    transaction: &Transaction<'_>,
    data: &Value,
    created: i64,
    column: &str,
    property: &str,
) -> Result<(), StoreError> {
    let Some(session_id) = session_of(data) else {
        return Ok(());
    };
    let encoded = db::encode_json_opt(data.get(property))?;
    transaction.execute(
        &format!(
            "UPDATE session_v2 SET {column} = ?2, time_updated = max(coalesce(time_updated, 0), ?3)
             WHERE id = ?1"
        ),
        params![session_id, encoded, created],
    )?;
    Ok(())
}

fn project_moved(
    transaction: &Transaction<'_>,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let Some(session_id) = session_of(data) else {
        return Ok(());
    };
    let directory = data
        .get("location")
        .and_then(|location| location.get("directory"))
        .and_then(Value::as_str);
    let project_id = field(data, "projectID");
    if let Some(project_id) = project_id {
        ensure_project(
            transaction,
            project_id,
            directory.unwrap_or_default(),
            created,
        )?;
    }
    transaction.execute(
        "UPDATE session_v2
         SET directory = coalesce(?2, directory),
             project_id = coalesce(?3, project_id),
             path = ?4,
             time_updated = max(coalesce(time_updated, 0), ?5)
         WHERE id = ?1",
        params![
            session_id,
            directory,
            project_id,
            field(data, "subpath"),
            created
        ],
    )?;
    Ok(())
}

fn project_viewed(transaction: &Transaction<'_>, data: &Value) -> Result<(), StoreError> {
    let Some(session_id) = session_of(data) else {
        return Ok(());
    };
    let Some(idle) = data.get("idle").and_then(Value::as_i64) else {
        return Ok(());
    };
    transaction.execute(
        "UPDATE session_v2 SET time_viewed = max(coalesce(time_viewed, ?2), ?2) WHERE id = ?1",
        params![session_id, idle],
    )?;
    Ok(())
}

fn project_archived(
    transaction: &Transaction<'_>,
    data: &Value,
    created: i64,
    archived: bool,
) -> Result<(), StoreError> {
    let Some(session_id) = session_of(data) else {
        return Ok(());
    };
    if archived {
        transaction.execute(
            "UPDATE session_v2
             SET time_archived = ?2, time_updated = max(coalesce(time_updated, 0), ?2)
             WHERE id = ?1",
            params![session_id, created],
        )?;
    } else {
        transaction.execute(
            "UPDATE session_v2 SET time_archived = NULL, time_updated = ?2 WHERE id = ?1",
            params![session_id, created],
        )?;
    }
    Ok(())
}

fn project_deleted(transaction: &Transaction<'_>, data: &Value) -> Result<(), StoreError> {
    let Some(session_id) = session_of(data) else {
        return Ok(());
    };
    delete_tree(transaction, session_id)?;
    Ok(())
}

fn project_synthetic(
    transaction: &Transaction<'_>,
    event_id: &str,
    data: &Value,
    seq: i64,
    created: i64,
) -> Result<(), StoreError> {
    let Some(session_id) = session_of(data) else {
        return Ok(());
    };
    let Value::Object(mut body) = data.clone() else {
        return Ok(());
    };
    body.remove("sessionID");
    if !body.contains_key("time") {
        body.insert("time".to_owned(), json!({ "created": created }));
    }
    let encoded = db::encode_json(&Value::Object(body))?;
    let message_id = message_id_from_event(event_id);
    transaction.execute(
        "INSERT OR IGNORE INTO session_message
            (id, session_id, type, seq, data, time_created, time_updated)
         VALUES (?1, ?2, 'synthetic', ?3, ?4, ?5, ?5)",
        params![message_id, session_id, seq, encoded, created],
    )?;
    db::touch_session(transaction, session_id, created)?;
    Ok(())
}

fn project_content_updated(
    transaction: &Transaction<'_>,
    data: &Value,
    created: i64,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(message_id), Some(content)) = (
        session_of(data),
        field(data, "messageID"),
        data.get("content"),
    ) else {
        return Ok(());
    };
    let existing: Option<String> = transaction
        .query_row(
            "SELECT data FROM session_message WHERE id = ?1 AND session_id = ?2",
            params![message_id, session_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(existing) = existing else {
        return Ok(());
    };
    let mut value = db::decode_json(&existing)?;
    if let Value::Object(map) = &mut value {
        map.insert("content".to_owned(), content.clone());
    }
    let encoded = db::encode_json(&value)?;
    transaction.execute(
        "UPDATE session_message
         SET data = ?3, time_updated = max(coalesce(time_updated, 0), ?4)
         WHERE id = ?1 AND session_id = ?2",
        params![message_id, session_id, encoded, created],
    )?;
    Ok(())
}

fn message_id_from_event(event_id: &str) -> String {
    format!("msg_{}", event_id.strip_prefix("evt_").unwrap_or(event_id))
}
