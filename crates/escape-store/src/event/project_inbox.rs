use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value};

use crate::db;
use crate::error::StoreError;
use crate::inbox::{Delivery, KINDS as INBOX_KINDS};
use crate::message;

use super::project::{field, session_of};

pub(super) fn project_inbox_enqueued(
    transaction: &Transaction<'_>,
    data: &Value,
    seq: i64,
    created: i64,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(inbox_id), Some(item)) =
        (session_of(data), field(data, "inboxID"), data.get("item"))
    else {
        return Ok(());
    };
    let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
    if !INBOX_KINDS.contains(&kind) {
        return Err(StoreError::Invalid(format!("unknown inbox type {kind:?}")));
    }
    let delivery = Delivery::parse(
        item.get("delivery")
            .and_then(Value::as_str)
            .unwrap_or("queue"),
    )?;
    let payload = item
        .get("payload")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let encoded = db::encode_json(&payload)?;
    transaction.execute(
        "INSERT OR IGNORE INTO session_inbox
            (id, session_id, type, payload, delivery, enqueued_seq, time_created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            inbox_id,
            session_id,
            kind,
            encoded,
            delivery.as_str(),
            seq,
            created
        ],
    )?;
    db::touch_session(transaction, session_id, created)?;
    Ok(())
}

pub(super) fn project_inbox_delivered(
    transaction: &Transaction<'_>,
    data: &Value,
    seq: i64,
    created: i64,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(inbox_id)) = (session_of(data), field(data, "inboxID")) else {
        return Ok(());
    };
    let row: Option<(String, String)> = transaction
        .query_row(
            "SELECT type, payload FROM session_inbox WHERE id = ?1 AND session_id = ?2",
            params![inbox_id, session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((kind, payload)) = row else {
        return Ok(());
    };
    transaction.execute(
        "DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2",
        params![inbox_id, session_id],
    )?;
    // A row admitted through `enqueue_materialized` or `enqueue_steer` already
    // owns its message; replaying this event must flip its delivery marker
    // (or preserve a cancelled marker) instead of inserting a second row.
    match crate::inbox::mark_delivered_materialized(transaction, session_id, inbox_id)? {
        crate::inbox::MaterializedDelivery::Delivered(_)
        | crate::inbox::MaterializedDelivery::Cancelled => {}
        crate::inbox::MaterializedDelivery::NotMaterialized => {
            if kind != "move" && kind != "compaction" {
                let kind = crate::inbox::message_kind(&kind);
                let payload: Value = db::decode_json(&payload)?;
                let body = message::body_with_time(&payload, created)?;
                let fts_body = crate::doctor::extract_fts_body(&body);
                let encoded = db::encode_json(&body)?;
                let inserted = transaction.execute(
                    "INSERT OR IGNORE INTO session_message
                        (id, session_id, type, seq, data, time_created, time_updated)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![inbox_id, session_id, kind, seq, encoded, created],
                )?;
                if inserted > 0 {
                    crate::doctor::upsert_message_fts_body(
                        transaction,
                        session_id,
                        inbox_id,
                        &fts_body,
                    )?;
                }
            }
        }
    }
    db::touch_session(transaction, session_id, created)?;
    Ok(())
}

pub(super) fn project_inbox_cancelled(
    transaction: &Transaction<'_>,
    data: &Value,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(inbox_id)) = (session_of(data), field(data, "inboxID")) else {
        return Ok(());
    };
    transaction.execute(
        "DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2",
        params![inbox_id, session_id],
    )?;
    // Replaying the cancellation keeps any undelivered materialised message
    // (or legacy peer row) with a cancelled marker, matching
    // `Store::cancel_inbox`.
    crate::inbox::cancel_materialized_message(transaction, session_id, inbox_id)?;
    Ok(())
}

pub(super) fn project_delivery_changed(
    transaction: &Transaction<'_>,
    data: &Value,
) -> Result<(), StoreError> {
    let (Some(session_id), Some(inbox_id), Some(delivery)) = (
        session_of(data),
        field(data, "inboxID"),
        field(data, "delivery"),
    ) else {
        return Ok(());
    };
    let delivery = Delivery::parse(delivery)?;
    transaction.execute(
        "UPDATE session_inbox SET delivery = ?3 WHERE id = ?1 AND session_id = ?2",
        params![inbox_id, session_id, delivery.as_str()],
    )?;
    Ok(())
}
