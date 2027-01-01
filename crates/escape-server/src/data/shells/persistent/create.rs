//! Shared persistent-PTY creation path for both alias surfaces.

use std::collections::BTreeMap;
use std::path::PathBuf;

use escape_pty::CreatePty;
use escape_types::{ApiError, EventEnvelope, EventLocation};
use serde_json::{Value, json};

use crate::AppState;
use crate::error::ErrorResponse;

use super::super::util::lock;
use super::PtySize;
use super::state::{BINDINGS, Binding, CURRENT, pty_error, require_pty};
use super::wire::persistent_info;

#[allow(clippy::too_many_arguments)]
pub(super) fn create_persistent(
    state: &AppState,
    session_id: &str,
    command: Option<String>,
    args: Vec<String>,
    cwd: PathBuf,
    event_directory: Option<String>,
    title: String,
    mut env: BTreeMap<String, String>,
    size: Option<PtySize>,
) -> Result<Value, ErrorResponse> {
    if !session_id.starts_with("ses") {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "InvalidRequestError",
            "sessionID must be a Session.ID",
        )));
    }
    let manager = require_pty(state)?;
    let (cols, rows) = size.map_or((80, 24), |size| (size.cols, size.rows));
    if cols == 0 || rows == 0 {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "SchemaError",
            "pty size rows and cols must be positive",
        )));
    }
    env.insert("ESCAPE_SESSION_ID".to_owned(), session_id.to_owned());
    let info = manager
        .create(CreatePty {
            id: None,
            shell: command,
            args,
            cwd: cwd.clone(),
            location: Some(cwd),
            env,
            env_remove: Vec::new(),
            cols,
            rows,
            title: Some(title),
        })
        .map_err(|error| ErrorResponse::from(pty_error(error)))?;
    lock(&BINDINGS).insert(
        info.id.clone(),
        Binding {
            session_id: session_id.to_owned(),
        },
    );
    lock(&CURRENT).insert(session_id.to_owned(), info.id.clone());
    let terminal = persistent_info(&info, session_id);
    let mut event = EventEnvelope::now(
        "persistent-pty.added",
        json!({ "sessionID": session_id, "terminal": terminal }),
    );
    event.location = Some(EventLocation {
        directory: event_directory
            .unwrap_or_else(|| state.directory().to_string_lossy().into_owned()),
    });
    state.publish(event);
    Ok(terminal)
}
