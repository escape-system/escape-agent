//! Session bindings, the current-terminal pointer and PTY error mapping.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use escape_pty::{PtyError, PtyManager};
use escape_types::ApiError;
use serde_json::{Value, json};

use crate::AppState;
use crate::error::ErrorResponse;

use super::super::util::lock;

#[derive(Debug, Clone)]
pub(super) struct Binding {
    pub(super) session_id: String,
}

pub(super) static BINDINGS: LazyLock<Mutex<HashMap<String, Binding>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) static CURRENT: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn binding(id: &str) -> Result<String, ErrorResponse> {
    lock(&BINDINGS)
        .get(id)
        .map(|binding| binding.session_id.clone())
        .ok_or_else(|| ErrorResponse::from(pty_not_found(id)))
}

pub(super) fn require_pty(state: &AppState) -> Result<&Arc<PtyManager>, ErrorResponse> {
    state.pty().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable("pty manager not available"))
    })
}

pub(super) fn pty_not_found(id: &str) -> ApiError {
    ApiError::not_found("PtyNotFoundError", format!("PTY session not found: {id}"))
        .with("ptyID", json!(id))
}

pub(super) async fn session_directory(state: &AppState, session_id: &str) -> Option<PathBuf> {
    let store = state.store()?;
    let session = store.get_session(session_id).await.ok()??;
    session
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

pub(super) fn pty_error(error: PtyError) -> ApiError {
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
