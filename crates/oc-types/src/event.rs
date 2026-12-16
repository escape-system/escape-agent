//! Event envelope shared by the SSE feed and the durable session log.

use std::sync::OnceLock;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::id::EventId;
use crate::location::EventLocation;

/// Durable marker present only on persisted events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Durable {
    #[serde(rename = "aggregateID")]
    pub aggregate_id: String,
    pub seq: i64,
    pub version: u32,
}

/// Wire envelope for `GET /api/event` and `GET /api/session/:id/log`.
#[derive(Debug, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: EventId,
    /// Omitted on `server.connected` (upstream behavior).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<EventLocation>,
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub durable: Option<Durable>,
    /// Serialized complete SSE frame (`data: <json>\n\n`). Shared across every
    /// subscriber of the broadcast bus so an event is encoded once.
    #[serde(skip)]
    sse_frame: OnceLock<Bytes>,
}

impl Clone for EventEnvelope {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            created: self.created,
            kind: self.kind.clone(),
            metadata: self.metadata.clone(),
            location: self.location.clone(),
            data: self.data.clone(),
            durable: self.durable.clone(),
            // A clone may be mutated before it is published, so it never
            // inherits the source envelope's cached frame.
            sse_frame: OnceLock::new(),
        }
    }
}

impl PartialEq for EventEnvelope {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.created == other.created
            && self.kind == other.kind
            && self.metadata == other.metadata
            && self.location == other.location
            && self.data == other.data
            && self.durable == other.durable
    }
}

impl Eq for EventEnvelope {}

impl EventEnvelope {
    /// Build an envelope from every wire field.
    #[must_use]
    pub fn from_parts(
        id: EventId,
        created: Option<i64>,
        kind: impl Into<String>,
        metadata: Option<Value>,
        location: Option<EventLocation>,
        data: Value,
        durable: Option<Durable>,
    ) -> Self {
        Self {
            id,
            created,
            kind: kind.into(),
            metadata,
            location,
            data,
            durable,
            sse_frame: OnceLock::new(),
        }
    }

    /// Build a non-durable event with the current timestamp.
    #[must_use]
    pub fn now(kind: impl Into<String>, data: Value) -> Self {
        Self::from_parts(
            EventId::new(),
            Some(crate::now_millis()),
            kind,
            None,
            None,
            data,
            None,
        )
    }

    /// The mandatory first frame of every SSE connection.
    #[must_use]
    pub fn connected() -> Self {
        Self::from_parts(
            EventId::new(),
            None,
            "server.connected",
            None,
            None,
            Value::Object(serde_json::Map::new()),
            None,
        )
    }

    /// The complete SSE wire frame (`data: <compact json>\n\n`), encoded once
    /// and cached on the envelope.
    ///
    /// # Panics
    ///
    /// Panics only if the envelope contains a non-string map key, which cannot
    /// happen for values built by this crate.
    #[must_use]
    pub fn sse_frame(&self) -> &Bytes {
        self.sse_frame.get_or_init(|| {
            let json = serde_json::to_vec(self).expect("event envelope is serializable");
            let mut frame = Vec::with_capacity(json.len() + 8);
            frame.extend_from_slice(b"data: ");
            frame.extend_from_slice(&json);
            frame.extend_from_slice(b"\n\n");
            Bytes::from(frame)
        })
    }

    /// Serialize the envelope for an SSE `data:` line.
    ///
    /// # Panics
    ///
    /// Panics only if the envelope contains a non-string map key, which cannot
    /// happen for values built by this crate.
    #[must_use]
    pub fn to_sse_data(&self) -> String {
        let frame: &[u8] = self.sse_frame();
        let body = frame
            .strip_prefix(b"data: ")
            .and_then(|rest| rest.strip_suffix(b"\n\n"))
            .unwrap_or(frame);
        String::from_utf8(body.to_vec()).expect("event envelope frame is valid UTF-8")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_has_no_created_or_durable() {
        let json = serde_json::to_value(EventEnvelope::connected()).unwrap();
        assert_eq!(json["type"], "server.connected");
        assert!(json.get("created").is_none());
        assert!(json.get("durable").is_none());
        assert_eq!(json["data"], serde_json::json!({}));
    }

    #[test]
    fn optional_fields_are_omitted_not_null() {
        let event = EventEnvelope::now("test.event", serde_json::json!({"a": 1}));
        let json = serde_json::to_string(&event).unwrap();
        assert!(!json.contains("null"));
        assert!(json.contains("\"type\":\"test.event\""));
    }

    #[test]
    fn sse_frame_is_exact_wire_frame_and_cached() {
        let event = EventEnvelope::now("test.event", serde_json::json!({"a": 1}));
        let json = serde_json::to_string(&event).unwrap();
        let expected = format!("data: {json}\n\n");
        let first = event.sse_frame();
        assert_eq!(first.as_ref(), expected.as_bytes());
        let second = event.sse_frame();
        assert!(std::ptr::eq(first, second), "frame must be cached");
        assert_eq!(event.to_sse_data(), json);
    }

    #[test]
    fn clone_resets_cached_frame_and_equality_ignores_cache() {
        let event = EventEnvelope::now("original", serde_json::json!({}));
        let original_frame = event.sse_frame().clone();
        let mut cloned = event.clone();
        assert_eq!(event, cloned);
        cloned.kind = "changed".to_owned();
        assert_ne!(event, cloned);
        let frame = String::from_utf8(cloned.sse_frame().to_vec()).unwrap();
        assert!(frame.contains("\"type\":\"changed\""), "{frame}");
        assert_eq!(event.sse_frame().as_ref(), original_frame.as_ref());
        assert!(!std::ptr::eq(event.sse_frame(), cloned.sse_frame()));
    }

    #[test]
    fn deserialization_starts_with_empty_frame_cache() {
        let event = EventEnvelope::now("round.trip", serde_json::json!({"k": "v"}));
        let json = serde_json::to_string(&event).unwrap();
        let parsed: EventEnvelope = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, event);
        assert_eq!(parsed.to_sse_data(), json);
        assert_eq!(
            parsed.sse_frame().as_ref(),
            format!("data: {json}\n\n").as_bytes()
        );
    }
}
