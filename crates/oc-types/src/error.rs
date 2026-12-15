//! Effect-compatible tagged error bodies.

use std::collections::BTreeMap;

use serde::{Serialize, Serializer};
use serde_json::{Value, json};

/// An error serialized as `{"_tag": "...", "message": "...", ...}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    status: u16,
    tag: String,
    message: String,
    extra: BTreeMap<String, Value>,
}

impl ApiError {
    #[must_use]
    pub fn new(status: u16, tag: impl Into<String>, message: impl Into<String>) -> Self {
        let normalized_status = if (100..=599).contains(&status) {
            status
        } else {
            500
        };
        Self {
            status: normalized_status,
            tag: tag.into(),
            message: message.into(),
            extra: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn unauthorized() -> Self {
        Self::new(401, "UnauthorizedError", "Authentication required")
    }

    #[must_use]
    pub fn not_found(tag: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(404, tag, message)
    }

    #[must_use]
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, "BadRequestError", message)
    }

    #[must_use]
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, "ConflictError", message)
    }

    #[must_use]
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(503, "ServiceUnavailableError", message)
    }

    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, "InternalError", message)
    }

    /// Attach an entity-specific field to the error body.
    ///
    /// Reserved keys (`_tag`, `message`) and `Value::Null` are ignored so
    /// core invariants and the no-null wire rule hold.
    #[must_use]
    pub fn with(mut self, key: impl Into<String>, value: Value) -> Self {
        let key = key.into();
        if key == "_tag" || key == "message" || value.is_null() {
            return self;
        }
        self.extra.insert(key, value);
        self
    }

    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub fn extra(&self) -> &BTreeMap<String, Value> {
        &self.extra
    }

    #[must_use]
    pub fn body(&self) -> Value {
        let mut map = serde_json::Map::new();
        for (key, value) in &self.extra {
            if key != "_tag" && key != "message" && !value.is_null() {
                map.insert(key.clone(), value.clone());
            }
        }
        map.insert("_tag".to_owned(), json!(self.tag));
        map.insert("message".to_owned(), json!(self.message));
        Value::Object(map)
    }
}

impl Serialize for ApiError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.body().serialize(serializer)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.tag, self.message)
    }
}

impl std::error::Error for ApiError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_protects_reserved_fields_and_omits_null() {
        let err = ApiError::bad_request("invalid input")
            .with("_tag", json!("Spoofed"))
            .with("message", json!("overwritten"))
            .with("nullable", Value::Null)
            .with("field", json!("path"));
        let body = err.body();
        assert_eq!(body["_tag"], "BadRequestError");
        assert_eq!(body["message"], "invalid input");
        assert_eq!(body["field"], "path");
        assert!(body.get("nullable").is_none());
        assert_eq!(err.message(), "invalid input");
        assert_eq!(err.extra().get("field"), Some(&json!("path")));
        assert_eq!(serde_json::to_value(&err).unwrap(), body);
    }

    #[test]
    fn invalid_status_normalizes_to_500() {
        assert_eq!(ApiError::new(0, "Bad", "msg").status(), 500);
        assert_eq!(ApiError::new(9999, "Bad", "msg").status(), 500);
        assert_eq!(ApiError::new(422, "Unprocessable", "msg").status(), 422);
    }
}
