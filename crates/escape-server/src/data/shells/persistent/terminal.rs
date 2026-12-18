//! `/api/experimental/session/:sid/terminal*` handlers.

use std::path::PathBuf;

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use escape_types::{ApiError, DataEnvelope};
use serde_json::{Value, json};

use crate::AppState;
use crate::data::{query_error, schema_error};
use crate::error::ErrorResponse;

use super::super::util::lock;
use super::create::create_persistent;
use super::state::{BINDINGS, CURRENT, pty_error, require_pty};
use super::wire::{end_cursor, persistent_info};
use super::{PersistentCreate, ReadParams};

/// `GET /api/experimental/session/:sid/terminal`
#[allow(clippy::needless_collect)] // the collect releases the bindings lock
pub async fn terminal_list(
    State(state): State<AppState>,
    AxumPath(sid): AxumPath<String>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let manager = require_pty(&state)?;
    let ids: Vec<String> = lock(&BINDINGS)
        .iter()
        .filter(|(_, binding)| binding.session_id == sid)
        .map(|(id, _)| (*id).clone())
        .collect();
    let mut terminals = Vec::new();
    for id in ids {
        if let Some(info) = manager.info(&id) {
            terminals.push(persistent_info(&info, &sid));
        }
    }
    Ok(Json(DataEnvelope::new(json!(terminals))))
}

/// `POST /api/experimental/session/:sid/terminal`
pub(crate) async fn terminal_create(
    State(state): State<AppState>,
    AxumPath(sid): AxumPath<String>,
    body: Result<Json<PersistentCreate>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(payload) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let cwd = match payload.cwd.filter(|value| !value.is_empty()) {
        Some(cwd) => PathBuf::from(cwd),
        None => session_directory(&state, &sid)
            .await
            .unwrap_or_else(|| state.directory().to_path_buf()),
    };
    let value = create_persistent(
        &state,
        &sid,
        payload.command,
        payload.args,
        cwd,
        payload.title,
        payload.env,
        payload.size,
    )?;
    Ok(Json(DataEnvelope::new(value)))
}

/// `GET /api/experimental/session/:sid/terminal/read`
pub(crate) async fn terminal_read(
    State(state): State<AppState>,
    AxumPath(sid): AxumPath<String>,
    params: Result<Query<ReadParams>, QueryRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let lines = match params.lines.as_deref() {
        None => None,
        Some(raw) => match raw.parse::<usize>() {
            Ok(lines) if (1..=65_535).contains(&lines) => Some(lines),
            _ => {
                return Err(ErrorResponse::from(ApiError::bad_request(
                    "lines must be an integer between 1 and 65535",
                )));
            }
        },
    };
    let manager = require_pty(&state)?;
    let Some(id) = lock(&CURRENT).get(&sid).cloned() else {
        return Ok(Json(DataEnvelope::new(Value::Null)));
    };
    let Some(binding) = lock(&BINDINGS).get(&id).cloned() else {
        lock(&CURRENT).remove(&sid);
        return Ok(Json(DataEnvelope::new(Value::Null)));
    };
    if binding.session_id != sid {
        lock(&CURRENT).remove(&sid);
        return Ok(Json(DataEnvelope::new(Value::Null)));
    }
    let Some(info) = manager.info(&id) else {
        lock(&CURRENT).remove(&sid);
        return Ok(Json(DataEnvelope::new(Value::Null)));
    };
    let rows = lines.unwrap_or(usize::from(info.rows));
    let text = manager
        .snapshot(&id, rows)
        .map_err(|error| ErrorResponse::from(pty_error(error)))?;
    let cursor = end_cursor(&text, info.cols, info.rows);
    Ok(Json(DataEnvelope::new(json!({
        "ptyID": info.id,
        "title": info.title.clone().unwrap_or_default(),
        "cwd": info.cwd.to_string_lossy().into_owned(),
        "foregroundProcess": Value::Null,
        "screen": {
            "text": text,
            "cols": u32::from(info.cols.max(1)),
            "rows": u32::from(info.rows.max(1)),
            "cursor": cursor,
        },
    }))))
}

async fn session_directory(state: &AppState, session_id: &str) -> Option<PathBuf> {
    let store = state.store()?;
    let session = store.get_session(session_id).await.ok()??;
    session
        .get("location")
        .and_then(|location| location.get("directory"))
        .and_then(Value::as_str)
        .map(PathBuf::from)
}
