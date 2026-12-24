use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};

use crate::db::{self, Store, in_tx, now_ms};
use crate::error::StoreError;
use crate::message;

use super::types::{Delivery, materializable, message_kind};

impl Store {
    /// Promotes one pending item into a visible message.
    ///
    /// Returns `None` when the item does not exist or is a control item (`move`,
    /// `compaction`) that the runner must handle itself.
    ///
    /// A row whose message was already materialised by
    /// [`Self::enqueue_materialized`] is detected through `metadata.inboxID`:
    /// that row is flipped to `metadata.delivered = true` with a
    /// `metadata.deliveredAt` timestamp and returned as-is, so promotion never
    /// inserts a second transcript row and never re-allocates its `seq`. Rows
    /// without the anchor (user prompts, legacy peers) keep the original
    /// insert-at-promotion path.
    pub async fn promote_inbox(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<Option<Value>, StoreError> {
        let session_id = session_id.to_owned();
        let id = id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let row: Option<(String, String, i64)> = transaction
                    .query_row(
                        "SELECT type, payload, time_created FROM session_inbox
                         WHERE id = ?1 AND session_id = ?2",
                        params![&id, &session_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                let Some((kind, payload, time_created)) = row else {
                    return Ok(None);
                };
                if !materializable(&kind) {
                    return Ok(None);
                }
                let removed = transaction.execute(
                    "DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                    params![&id, &session_id],
                )?;
                if removed == 0 {
                    // Not reachable today: the SELECT above and this DELETE run in
                    // one `TransactionBehavior::Immediate` transaction on the single
                    // serialized writer thread (`db::spawn_writer`), no trigger
                    // touches `session_inbox`, the only foreign key that could
                    // cascade (`session_v2`) cannot change inside that transaction,
                    // and a second process is excluded by the database PID lock. It
                    // is kept as a cheap defence should a multi-writer future ever
                    // appear: then the row could already be gone, and inserting
                    // here would materialize a duplicate transcript message.
                    // `None` is the documented "absent item" answer either way.
                    return Ok(None);
                }
                let kind = message_kind(&kind);
                let payload: Value = db::decode_json(&payload)?;
                match mark_delivered_materialized(transaction, &session_id, &id)? {
                    MaterializedDelivery::Delivered(delivered) => {
                        db::touch_session(transaction, &session_id, now_ms())?;
                        return Ok(Some(delivered));
                    }
                    MaterializedDelivery::Cancelled => {
                        return Ok(None);
                    }
                    MaterializedDelivery::NotMaterialized => {}
                }
                let body = message::body_with_time(&payload, time_created)?;
                let fts_body = crate::doctor::extract_fts_body(&body);
                let encoded = db::encode_json(&body)?;
                let seq = db::next_seq(transaction, &session_id)?;
                transaction.execute(
                    "INSERT INTO session_message
                        (id, session_id, type, seq, data, time_created, time_updated)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![&id, &session_id, &kind, seq, &encoded, time_created],
                )?;
                crate::doctor::upsert_message_fts_body(transaction, &session_id, &id, &fts_body)?;
                db::touch_session(transaction, &session_id, now_ms())?;
                Ok(Some(message::compose(
                    body,
                    &id,
                    &session_id,
                    kind,
                    time_created,
                )?))
            })
        })
        .await
    }

    /// Cancels one pending item. Returns whether an inbox row was removed.
    ///
    /// Materialised messages stay in the transcript: when a row was
    /// materialised at admission (`metadata.inboxID == id`) or belongs to a
    /// peer (`metadata.source == "peer"`) and has not yet been delivered, the
    /// message is kept and marked `metadata.cancelled = true` with
    /// `metadata.cancelledAt`. Legacy unmaterialised rows keep delete-only
    /// semantics, and an already-delivered row is not rewritten.
    ///
    /// This is the *cancellation* path (user cancel, stop withdrawing queued
    /// input). A caller whose message already exists because it is being
    /// *delivered* must use [`Self::consume_inbox`] instead, or the transcript
    /// would show a cancelled chip for a delivered message.
    pub async fn cancel_inbox(&self, session_id: &str, id: &str) -> Result<bool, StoreError> {
        let session_id = session_id.to_owned();
        let id = id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let removed = transaction.execute(
                    "DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                    params![&id, &session_id],
                )?;
                if removed > 0 && cancel_materialized_message(transaction, &session_id, &id)? {
                    db::touch_session(transaction, &session_id, now_ms())?;
                }
                Ok(removed > 0)
            })
        })
        .await
    }

    /// Consumes one pending item whose message row already exists. Returns
    /// whether an inbox row was removed.
    ///
    /// The counterpart of [`Self::cancel_inbox`] for the doorbell case: the
    /// caller materialised (or delivered) the message itself and only needs the
    /// pending row retired. Deleting it must not leave a cancelled marker on a
    /// message that is being delivered, so this method never touches
    /// `session_message`.
    pub async fn consume_inbox(&self, session_id: &str, id: &str) -> Result<bool, StoreError> {
        let session_id = session_id.to_owned();
        let id = id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let removed = transaction.execute(
                    "DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                    params![&id, &session_id],
                )?;
                Ok(removed > 0)
            })
        })
        .await
    }

    /// Marks a peer message row cancelled without deleting it.
    ///
    /// Returns `false` when there is no such row or it is not a peer
    /// (`metadata.source != "peer"`); the row is never deleted by this method.
    /// See [`Self::cancel_inbox`], which applies the same marker to an
    /// undelivered materialised peer row as part of the inbox cancellation.
    pub async fn mark_peer_cancelled(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> Result<bool, StoreError> {
        let session_id = session_id.to_owned();
        let message_id = message_id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let marked = cancel_peer_message(transaction, &session_id, &message_id, false)?;
                if marked {
                    db::touch_session(transaction, &session_id, now_ms())?;
                }
                Ok(marked)
            })
        })
        .await
    }

    /// Changes the delivery mode of one pending item.
    pub async fn set_delivery(
        &self,
        session_id: &str,
        id: &str,
        delivery: Delivery,
    ) -> Result<(), StoreError> {
        let session_id = session_id.to_owned();
        let id = id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let current: Option<String> = transaction
                    .query_row(
                        "SELECT delivery FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                        params![&id, &session_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                match current {
                    None => Err(StoreError::NotFound(format!("inbox item {id}"))),
                    Some(found) if found == delivery.as_str() => Ok(()),
                    Some(_) => {
                        transaction.execute(
                            "UPDATE session_inbox SET delivery = ?3
                             WHERE id = ?1 AND session_id = ?2",
                            params![&id, &session_id, delivery.as_str()],
                        )?;
                        Ok(())
                    }
                }
            })
        })
        .await
    }

    /// Updates the JSON payload of one pending inbox item in place (e.g., when
    /// coalescing a graded `/compact` / `/compaction` / `/compress` request).
    pub async fn update_inbox_payload(
        &self,
        session_id: &str,
        id: &str,
        payload: &Value,
    ) -> Result<(), StoreError> {
        if !payload.is_object() {
            return Err(StoreError::Invalid(
                "inbox payload must be a JSON object".to_owned(),
            ));
        }
        let session_id = session_id.to_owned();
        let id = id.to_owned();
        let encoded = db::encode_json(payload)?;
        let time = now_ms();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let changed = transaction.execute(
                    "UPDATE session_inbox SET payload = ?3 WHERE id = ?1 AND session_id = ?2",
                    params![&id, &session_id, &encoded],
                )?;
                if changed == 0 {
                    return Err(StoreError::NotFound(format!("inbox item {id}")));
                }
                db::touch_session(transaction, &session_id, time)?;
                Ok(())
            })
        })
        .await
    }
}

/// Outcome of attempting to deliver an already-materialised inbox message.
pub(crate) enum MaterializedDelivery {
    /// No message row carried this inbox id in `metadata.inboxID`.
    NotMaterialized,
    /// The materialised row was flipped to `metadata.delivered = true`.
    Delivered(Value),
    /// The materialised row was already cancelled; refused to mark delivered.
    Cancelled,
}

/// Flips an already-materialised message to delivered unless it was cancelled.
///
/// The row keeps its allocated `seq` and `time.created`.
pub(crate) fn mark_delivered_materialized(
    transaction: &Transaction<'_>,
    session_id: &str,
    id: &str,
) -> Result<MaterializedDelivery, StoreError> {
    let Some((encoded, kind, created)) = message_row(transaction, session_id, id)? else {
        return Ok(MaterializedDelivery::NotMaterialized);
    };
    let mut body = db::decode_json(&encoded)?;
    let fts_body = crate::doctor::extract_fts_body(&body);
    {
        let Value::Object(map) = &mut body else {
            return Ok(MaterializedDelivery::NotMaterialized);
        };
        if map
            .get("metadata")
            .and_then(|metadata| metadata.get("inboxID"))
            .and_then(Value::as_str)
            != Some(id)
        {
            return Ok(MaterializedDelivery::NotMaterialized);
        }
        if map
            .get("metadata")
            .and_then(|metadata| metadata.get("cancelled"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Ok(MaterializedDelivery::Cancelled);
        }
        let delivered_at = now_ms();
        let Value::Object(metadata) = map
            .entry("metadata".to_owned())
            .or_insert_with(|| Value::Object(Map::new()))
        else {
            return Ok(MaterializedDelivery::NotMaterialized);
        };
        metadata.insert("delivered".to_owned(), Value::Bool(true));
        metadata.insert("deliveredAt".to_owned(), json!(delivered_at));
        let encoded = db::encode_json(&body)?;
        transaction.execute(
            "UPDATE session_message
             SET data = ?3, time_updated = max(coalesce(time_updated, 0), ?4)
             WHERE id = ?1 AND session_id = ?2",
            params![id, session_id, encoded, delivered_at],
        )?;
    }
    crate::doctor::upsert_message_fts_body(transaction, session_id, id, &fts_body)?;
    message::compose(body, id, session_id, &kind, created).map(MaterializedDelivery::Delivered)
}

/// Sets `metadata.cancelled` on any undelivered materialised message row
/// (`metadata.inboxID == id`) or legacy peer row (`metadata.source == "peer"`).
pub(crate) fn cancel_materialized_message(
    transaction: &Transaction<'_>,
    session_id: &str,
    id: &str,
) -> Result<bool, StoreError> {
    cancel_message_row(transaction, session_id, id, false, true)
}

/// Sets `metadata.cancelled` on a peer message row.
///
/// `only_undelivered` restricts the marker to rows that were never promoted, so
/// cancelling an already-delivered row cannot rewrite consumed history.
pub(crate) fn cancel_peer_message(
    transaction: &Transaction<'_>,
    session_id: &str,
    id: &str,
    only_undelivered: bool,
) -> Result<bool, StoreError> {
    cancel_message_row(transaction, session_id, id, true, only_undelivered)
}

fn cancel_message_row(
    transaction: &Transaction<'_>,
    session_id: &str,
    id: &str,
    peer_only: bool,
    only_undelivered: bool,
) -> Result<bool, StoreError> {
    let Some((encoded, _, _)) = message_row(transaction, session_id, id)? else {
        return Ok(false);
    };
    let mut body = db::decode_json(&encoded)?;
    let cancelled_at = now_ms();
    {
        let Value::Object(map) = &mut body else {
            return Ok(false);
        };
        let Some(Value::Object(metadata)) = map.get_mut("metadata") else {
            return Ok(false);
        };
        let is_peer = metadata.get("source").and_then(Value::as_str) == Some("peer");
        let is_materialized = metadata.get("inboxID").and_then(Value::as_str) == Some(id);
        let eligible = if peer_only {
            is_peer
        } else {
            is_materialized || is_peer
        };
        if !eligible {
            return Ok(false);
        }
        if metadata.get("cancelled").and_then(Value::as_bool) == Some(true) {
            return Ok(false);
        }
        if only_undelivered && metadata.get("delivered").and_then(Value::as_bool) == Some(true) {
            return Ok(false);
        }
        metadata.insert("cancelled".to_owned(), Value::Bool(true));
        metadata.insert("cancelledAt".to_owned(), json!(cancelled_at));
        let encoded = db::encode_json(&body)?;
        transaction.execute(
            "UPDATE session_message
             SET data = ?3, time_updated = max(coalesce(time_updated, 0), ?4)
             WHERE id = ?1 AND session_id = ?2",
            params![id, session_id, encoded, cancelled_at],
        )?;
    }
    Ok(true)
}

/// Reads one stored message: body, type and creation time.
fn message_row(
    transaction: &Transaction<'_>,
    session_id: &str,
    id: &str,
) -> Result<Option<(String, String, i64)>, StoreError> {
    transaction
        .query_row(
            "SELECT data, type, time_created FROM session_message
             WHERE id = ?1 AND session_id = ?2",
            params![id, session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(StoreError::from)
}
