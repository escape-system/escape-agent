use escape_types::MessageId;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db;
use crate::error::StoreError;
use crate::session::ensure_session;

/// How the runner should consume a pending item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    /// Deliver mid-step.
    #[default]
    Steer,
    /// Deliver at the next boundary.
    Queue,
}

impl Delivery {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Steer => "steer",
            Self::Queue => "queue",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "steer" => Ok(Self::Steer),
            "queue" => Ok(Self::Queue),
            other => Err(StoreError::Invalid(format!(
                "unknown delivery mode {other:?}"
            ))),
        }
    }
}

/// Message type a promoted inbox row gets.
///
/// `peer` and `observer` are additive inbox kinds, but the wire message union
/// (`SessionMessageInfo`) is `user|synthetic|system|skill|shell|assistant|
/// compaction|idle|agent-switched|model-switched|location-switched`. Rows of a
/// kind the wire cannot carry are promoted as `synthetic`; the sender metadata
/// already lives in the payload (`metadata.source`, `from`, `agent`, `kind`), so
/// no information is lost and the client can render the row instead of
/// dropping an unknown type. Legacy `peer` rows written before this rule are
/// normalized by the same function.
pub(crate) fn message_kind(kind: &str) -> &str {
    match kind {
        "peer" | "observer" => "synthetic",
        other => other,
    }
}

#[derive(Debug, Clone)]
pub struct NewInbox {
    /// Message id the item will get when promoted (`msg_…`).
    pub id: String,
    /// Owning session.
    pub session_id: String,
    /// Item discriminator: `user`, `synthetic`, `compaction` or `move`.
    pub kind: String,
    /// Wire payload object.
    pub payload: Value,
    /// Delivery mode.
    pub delivery: Delivery,
}

/// A persisted `session_inbox` row.
///
/// [`crate::Store::enqueue_materialized`] returns it together with the transcript
/// message it committed, so a caller can describe the queued item from the
/// values the database holds instead of re-reading them.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxRow {
    /// Inbox item id (also the id of the materialised message).
    pub id: String,
    /// Owning session.
    pub session_id: String,
    /// Stored item discriminator (`user`, `synthetic`, `compaction`, `move`,
    /// `peer` or `observer`).
    pub kind: String,
    /// Wire payload object.
    pub payload: Value,
    /// Delivery mode.
    pub delivery: Delivery,
    /// Enqueue time in epoch milliseconds; also the materialised message's
    /// `time.created`.
    pub time_created: i64,
}

impl InboxRow {
    /// The message id this item becomes.
    #[must_use]
    pub fn message_id(&self) -> MessageId {
        MessageId::from_wire(self.id.clone())
    }

    /// The wire `Session.Inbox.Info` object, byte-identical to what
    /// [`crate::Store::enqueue`] returns (legacy `peer`/`observer` kinds are surfaced
    /// as the wire-valid kind they materialise to).
    #[must_use]
    pub fn to_wire(&self) -> Value {
        json!({
            "id": self.id,
            "sessionID": self.session_id,
            "type": message_kind(&self.kind),
            "payload": self.payload,
            "delivery": self.delivery.as_str(),
            "time": { "created": self.time_created },
        })
    }
}

/// Kinds accepted by the inbox.
pub(crate) const KINDS: [&str; 6] = [
    "user",
    "synthetic",
    "compaction",
    "move",
    "peer",
    "observer",
];

/// Kinds that carry a transcript message; the other two are control items.
pub(super) fn materializable(kind: &str) -> bool {
    kind != "move" && kind != "compaction"
}

/// The shared admission validation: a JSON-object payload and a known kind.
pub(super) fn validate_inbox(item: &NewInbox) -> Result<(), StoreError> {
    if !item.payload.is_object() {
        return Err(StoreError::Invalid(
            "inbox payload must be a JSON object".to_owned(),
        ));
    }
    if !KINDS.contains(&item.kind.as_str()) {
        return Err(StoreError::Invalid(format!(
            "unknown inbox type {:?}",
            item.kind
        )));
    }
    Ok(())
}

/// The single inbox-insert code path used by every admission method.
///
/// It validates nothing itself — callers run [`validate_inbox`] first — so a
/// new admission variant cannot drift from the duplicate check, the sequence
/// allocation order or the session watermark.
pub(super) fn insert_inbox_row(
    transaction: &Transaction<'_>,
    id: &str,
    session_id: &str,
    kind: &str,
    encoded_payload: &str,
    delivery: Delivery,
    time: i64,
) -> Result<(), StoreError> {
    ensure_session(transaction, session_id)?;
    let existing: Option<i64> = transaction
        .query_row("SELECT 1 FROM session_inbox WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    if existing.is_some() {
        return Err(StoreError::Conflict(format!(
            "inbox item {id} already exists"
        )));
    }
    let seq = db::next_seq(transaction, session_id)?;
    transaction.execute(
        "INSERT INTO session_inbox
            (id, session_id, type, payload, delivery, enqueued_seq, time_created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            session_id,
            kind,
            encoded_payload,
            delivery.as_str(),
            seq,
            time
        ],
    )?;
    db::touch_session(transaction, session_id, time)?;
    Ok(())
}

/// Build the transcript body for a materialised inbox row.
///
/// Same shape [`crate::Store::promote_inbox`] produces (payload plus `time.created`),
/// with the delivery bookkeeping added under `metadata`: `inboxID` (the
/// promotion anchor), `delivered: false` and, for a `peer` row, `source:
/// "peer"`. Existing payload metadata is preserved; a payload that carries a
/// non-object `metadata` cannot hold the anchor and is rejected instead of
/// being silently reshaped.
pub(super) fn materialized_body(
    payload: &Value,
    inbox_id: &str,
    kind: &str,
    time: i64,
) -> Result<Value, StoreError> {
    let Value::Object(mut map) = payload.clone() else {
        return Err(StoreError::Invalid(
            "inbox payload must be a JSON object".to_owned(),
        ));
    };
    if !map.contains_key("time") {
        map.insert("time".to_owned(), json!({ "created": time }));
    }
    let mut metadata = match map.remove("metadata") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(existing)) => existing,
        Some(_) => {
            return Err(StoreError::Invalid(
                "inbox payload metadata must be a JSON object".to_owned(),
            ));
        }
    };
    if kind == "peer" {
        metadata
            .entry("source".to_owned())
            .or_insert_with(|| Value::String("peer".to_owned()));
    }
    metadata.insert("inboxID".to_owned(), Value::String(inbox_id.to_owned()));
    metadata.insert("delivered".to_owned(), Value::Bool(false));
    map.insert("metadata".to_owned(), Value::Object(metadata));
    Ok(Value::Object(map))
}

pub(super) fn inbox_value(row: &rusqlite::Row<'_>) -> Result<Value, StoreError> {
    let id: String = row.get(0)?;
    let session_id: String = row.get(1)?;
    let kind: String = row.get(2)?;
    let payload: String = row.get(3)?;
    let delivery: String = row.get(4)?;
    let time_created: i64 = row.get(5)?;
    Delivery::parse(&delivery)?;
    let payload = db::decode_json(&payload)?;
    // Legacy `peer`/`observer` rows are surfaced as the wire-valid kind they
    // promote to; a client union that only knows the upstream four kinds must
    // still render a queued badge for them.
    Ok(json!({
        "id": id,
        "sessionID": session_id,
        "type": message_kind(&kind),
        "payload": payload,
        "delivery": delivery,
        "time": { "created": time_created },
    }))
}
