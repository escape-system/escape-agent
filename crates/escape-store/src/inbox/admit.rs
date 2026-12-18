use escape_types::MessageId;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::db::{self, Store, in_tx, now_ms};
use crate::error::StoreError;
use crate::message;

use super::types::{
    Delivery, InboxRow, NewInbox, inbox_value, insert_inbox_row, materializable, materialized_body,
    message_kind, validate_inbox,
};

impl Store {
    /// Enqueues pending input. A duplicate id is a `Conflict` error.
    pub async fn enqueue(&self, new: NewInbox) -> Result<Value, StoreError> {
        validate_inbox(&new)?;
        let NewInbox {
            id,
            session_id,
            kind,
            payload,
            delivery,
        } = new;
        let encoded = db::encode_json(&payload)?;
        let time = now_ms();
        let id_for_read = id.clone();
        let session_for_read = session_id.clone();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                insert_inbox_row(
                    transaction,
                    &id,
                    &session_id,
                    &kind,
                    &encoded,
                    delivery,
                    time,
                )
            })
        })
        .await?;
        self.inbox_item(&session_for_read, &id_for_read)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("inbox item {id_for_read}")))
    }

    /// Enqueues a `steer` item and materialises its message row atomically.
    ///
    /// [`Self::enqueue`] followed by [`Self::append_message`] is two
    /// transactions. A caller that admits a mid-turn prompt (`POST
    /// /api/session/:sid/prompt` with `delivery: "steer"`) needs both rows or
    /// neither: the inbox row alone would be promoted by the runtime on the
    /// next turn even though the caller was told the prompt failed. This method
    /// commits the inbox row and the message row together, so a failed message
    /// insert leaves no executable row behind.
    ///
    /// The message body is the inbox payload plus `time.created` (the same
    /// contract [`Self::promote_inbox`] applies) and the message type is the
    /// wire-normalized kind: the additive `peer`/`observer` kinds materialise
    /// as `synthetic` exactly like [`Self::promote_inbox`] does, because the
    /// message union has no such type. Only [`Delivery::Steer`] is accepted:
    /// `queue` and control kinds stay inbox-only until the runtime promotes
    /// them, and a materialised `queue` row would leak into the running turn.
    ///
    /// A message id that already exists in another session violates the
    /// database-wide `session_message.id` primary key; the resulting
    /// [`StoreError::Sqlite`] is surfaced unchanged (matching
    /// [`Self::append_message`]) and the transaction rolls back both rows.
    pub async fn enqueue_steer(&self, new: NewInbox) -> Result<Value, StoreError> {
        validate_inbox(&new)?;
        if new.delivery != Delivery::Steer {
            return Err(StoreError::Invalid(
                "materialised admission requires steer delivery".to_owned(),
            ));
        }
        let NewInbox {
            id,
            session_id,
            kind,
            payload,
            delivery,
        } = new;
        // Same normalization `promote_inbox`/`inbox_value` apply: a `peer` or
        // `observer` steer must not materialise an off-union message type. The
        // row itself is stored under the normalized kind, which is idempotent
        // for every other kind.
        let kind = message_kind(&kind).to_owned();
        let time = now_ms();
        let body = message::body_with_time(&payload, time)?;
        let encoded_payload = db::encode_json(&payload)?;
        let encoded_body = db::encode_json(&body)?;
        let item = json!({
            "id": id,
            "sessionID": session_id,
            "type": kind,
            "payload": payload,
            "delivery": delivery.as_str(),
            "time": { "created": time },
        });
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                // Same allocation order as `enqueue` + `append_message`, so a
                // promoted row keeps its admission seq.
                insert_inbox_row(
                    transaction,
                    &id,
                    &session_id,
                    &kind,
                    &encoded_payload,
                    delivery,
                    time,
                )?;
                let message_seq = db::next_seq(transaction, &session_id)?;
                transaction.execute(
                    "INSERT INTO session_message
                        (id, session_id, type, seq, data, time_created, time_updated)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![&id, &session_id, &kind, message_seq, &encoded_body, time],
                )?;
                db::touch_session(transaction, &session_id, time)?;
                Ok(())
            })
        })
        .await?;
        Ok(item)
    }

    /// Enqueues pending input and materialises its transcript message in one
    /// transaction.
    ///
    /// [`Self::enqueue`] leaves a row invisible to every transcript reader
    /// until the runtime promotes it. A peer message that is queued and then
    /// cancelled therefore never becomes a message and disappears from history
    /// entirely, and a queued-then-delivered one only appears when its turn
    /// starts. This method commits the inbox doorbell and the transcript row
    /// together at admission time: the message is visible immediately (with
    /// `metadata.delivered = false`) and a cancellation can keep it with a
    /// cancelled marker instead of deleting the only record.
    ///
    /// The message type is [`message_kind`] of the inbox kind — `peer` and
    /// `observer` materialise as `synthetic` exactly like [`Self::promote_inbox`]
    /// does. The body is the inbox payload plus `time.created` and the merged
    /// `metadata` described on [`materialized_body`]. Both rows are committed
    /// or neither is.
    ///
    /// Control kinds (`move`, `compaction`) have no transcript message and are
    /// rejected. Promotion must follow: [`Self::promote_inbox`] detects
    /// `metadata.inboxID` and flips `delivered` instead of inserting a second
    /// row, so the enqueue-time `seq` is preserved.
    pub async fn enqueue_materialized(
        &self,
        item: &NewInbox,
    ) -> Result<(InboxRow, MessageId), StoreError> {
        validate_inbox(item)?;
        if !materializable(&item.kind) {
            return Err(StoreError::Invalid(format!(
                "inbox type {:?} cannot be materialised",
                item.kind
            )));
        }
        let id = item.id.clone();
        let session_id = item.session_id.clone();
        let kind = message_kind(&item.kind).to_owned();
        let time = now_ms();
        let body = materialized_body(&item.payload, &item.id, &item.kind, time)?;
        let encoded_payload = db::encode_json(&item.payload)?;
        let encoded_body = db::encode_json(&body)?;
        let delivery = item.delivery;
        let stored_kind = item.kind.clone();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                insert_inbox_row(
                    transaction,
                    &id,
                    &session_id,
                    &stored_kind,
                    &encoded_payload,
                    delivery,
                    time,
                )?;
                // Same sequence source as `append_message`, so the row is
                // chronologically ordered where it was admitted.
                let seq = db::next_seq(transaction, &session_id)?;
                transaction.execute(
                    "INSERT INTO session_message
                        (id, session_id, type, seq, data, time_created, time_updated)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![&id, &session_id, &kind, seq, &encoded_body, time],
                )?;
                db::touch_session(transaction, &session_id, time)?;
                Ok(())
            })
        })
        .await?;
        Ok((
            InboxRow {
                id: item.id.clone(),
                session_id: item.session_id.clone(),
                kind: item.kind.clone(),
                payload: item.payload.clone(),
                delivery: item.delivery,
                time_created: time,
            },
            MessageId::from_wire(item.id.clone()),
        ))
    }

    /// Lists pending input in enqueue order.
    pub async fn list_inbox(&self, session_id: &str) -> Result<Vec<Value>, StoreError> {
        let session_id = session_id.to_owned();
        self.read(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, session_id, type, payload, delivery, time_created
                 FROM session_inbox WHERE session_id = ?1 ORDER BY enqueued_seq ASC",
            )?;
            let mut rows = statement.query([&session_id])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(inbox_value(row)?);
            }
            Ok(items)
        })
        .await
    }

    async fn inbox_item(&self, session_id: &str, id: &str) -> Result<Option<Value>, StoreError> {
        let session_id = session_id.to_owned();
        let id = id.to_owned();
        self.read(move |connection| {
            let row = connection
                .query_row(
                    "SELECT id, session_id, type, payload, delivery, time_created
                     FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                    params![&id, &session_id],
                    |row| Ok(inbox_value(row)),
                )
                .optional()?;
            row.transpose()
        })
        .await
    }
}
