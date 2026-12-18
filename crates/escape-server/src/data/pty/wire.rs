//! Wire shaping helpers shared by the `/api/pty` HTTP handlers.

use std::path::Path;
use std::sync::Arc;

use axum::Json;
use escape_pty::{PtyError, PtyInfo, PtyManager};
use escape_types::{ApiError, EventEnvelope, LocationEnvelope};
use serde_json::{Value, json};

use crate::AppState;
use crate::data::location::RequestLocation;

pub(super) fn envelope(location: &RequestLocation, data: Value) -> Json<LocationEnvelope<Value>> {
    Json(LocationEnvelope::new(location.reference(), data))
}

pub(super) fn publish(state: &AppState, kind: &str, data: Value, location: &RequestLocation) {
    let mut event = EventEnvelope::now(kind, data);
    event.location = Some(location.event());
    state.publish(event);
}

pub(super) fn require_pty(state: &AppState) -> Result<&Arc<PtyManager>, ApiError> {
    state
        .pty()
        .ok_or_else(|| ApiError::service_unavailable("pty manager not available"))
}

/// Whether `info` belongs to the request's location. A terminal created
/// without a location (only possible through the crate API) is visible to
/// nobody over HTTP.
pub(super) fn owned_by(info: &PtyInfo, resolved: &RequestLocation) -> bool {
    info.location.as_deref() == Some(Path::new(&resolved.directory))
}

pub(super) fn pty_not_found(id: &str) -> ApiError {
    ApiError::not_found("PtyNotFoundError", format!("PTY session not found: {id}"))
        .with("ptyID", json!(id))
}

#[allow(clippy::needless_pass_by_value)] // error values are consumed exactly once
pub(super) fn map_error(error: PtyError) -> ApiError {
    match error {
        PtyError::NotFound { id } => pty_not_found(&id),
        PtyError::Conflict { id } => {
            ApiError::conflict(format!("PTY session already exists: {id}"))
        }
        PtyError::Limit { limit } => {
            ApiError::conflict(format!("live terminal limit reached: {limit}"))
        }
        PtyError::Running { id } => ApiError::conflict(format!("PTY session is running: {id}")),
        PtyError::Exited { id } => ApiError::conflict(format!("PTY session has exited: {id}")),
        PtyError::RowGap { requested, oldest } => ApiError::bad_request(format!(
            "row {requested} is no longer retained (oldest retained row is {oldest})"
        )),
        PtyError::Operation { operation, message } => {
            ApiError::bad_request(format!("pty {operation} failed: {message}"))
        }
        PtyError::Shutdown => ApiError::service_unavailable("pty manager is shut down"),
    }
}

pub(super) fn info_value(info: &PtyInfo) -> Value {
    let mut value = serde_json::Map::new();
    value.insert("id".to_owned(), json!(info.id));
    value.insert(
        "title".to_owned(),
        json!(info.title.clone().unwrap_or_default()),
    );
    value.insert("command".to_owned(), json!(info.command));
    value.insert("args".to_owned(), json!(info.args));
    value.insert(
        "cwd".to_owned(),
        json!(info.cwd.to_string_lossy().into_owned()),
    );
    value.insert(
        "status".to_owned(),
        json!(if info.running { "running" } else { "exited" }),
    );
    value.insert("pid".to_owned(), json!(info.pid.unwrap_or(0)));
    if let Some(exit) = info.exit.filter(|exit| *exit >= 0) {
        value.insert("exitCode".to_owned(), json!(exit));
    }
    Value::Object(value)
}
