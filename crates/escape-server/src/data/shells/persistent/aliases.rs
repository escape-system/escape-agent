//! `/api/experimental/persistent-pty*` alias handlers.

use std::path::PathBuf;

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use escape_types::{ApiError, DataEnvelope, EventEnvelope, EventLocation};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::time::timeout;

use crate::AppState;
use crate::data::location;
use crate::data::{no_content, query_error, schema_error};
use crate::error::ErrorResponse;

use super::super::util::lock;
use super::super::{EXIT_WAIT, TICKET_HEADER};
use super::create::create_persistent;
use super::state::{
    BINDINGS, CURRENT, binding, pty_error, pty_not_found, require_pty, session_directory,
};
use super::wire::{end_cursor, persistent_info};
use super::{PersistentCreate, PersistentListParams, PersistentUpdate};

/// `GET /api/experimental/persistent-pty`
#[allow(clippy::needless_collect)] // the collect releases the bindings lock
pub(crate) async fn persistent_list(
    State(state): State<AppState>,
    params: Result<Query<PersistentListParams>, QueryRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let manager = require_pty(&state)?;
    let bindings: Vec<(String, String)> = lock(&BINDINGS)
        .iter()
        .filter(|(_, binding)| {
            params
                .session_id
                .as_deref()
                .is_none_or(|session| binding.session_id == session)
        })
        .map(|(id, binding)| ((*id).clone(), binding.session_id.clone()))
        .collect();
    let mut terminals = Vec::new();
    for (id, session_id) in bindings {
        if let Some(info) = manager.info(&id) {
            terminals.push(persistent_info(&info, &session_id));
        }
    }
    Ok(Json(DataEnvelope::new(Value::Array(terminals))))
}

/// `POST /api/experimental/persistent-pty`
pub(crate) async fn persistent_create(
    State(state): State<AppState>,
    body: Result<Json<PersistentCreate>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(payload) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let Some(session_id) = payload.session_id.filter(|value| !value.is_empty()) else {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "InvalidRequestError",
            "sessionID is required to create a persistent PTY",
        )));
    };
    let session_dir = session_directory(&state, &session_id).await;
    let event_directory = session_dir
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let cwd = payload
        .cwd
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or(session_dir)
        .unwrap_or_else(|| state.directory().to_path_buf());
    let value = create_persistent(
        &state,
        &session_id,
        payload.command,
        payload.args,
        cwd,
        event_directory,
        payload.title,
        payload.env,
        payload.size,
    )?;
    Ok(Json(DataEnvelope::new(value)))
}

/// `GET /api/experimental/persistent-pty/:id`
pub async fn persistent_get(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let manager = require_pty(&state)?;
    let session_id = binding(&id)?;
    let info = manager
        .info(&id)
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;
    Ok(Json(DataEnvelope::new(persistent_info(&info, &session_id))))
}

/// `PUT /api/experimental/persistent-pty/:id`
pub(crate) async fn persistent_update(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Result<Json<PersistentUpdate>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(payload) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let manager = require_pty(&state)?;
    let session_id = binding(&id)?;
    let Some(size) = payload.size else {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "InvalidRequestError",
            "size is required",
        )));
    };
    if size.cols == 0 || size.rows == 0 {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "SchemaError",
            "pty size rows and cols must be positive",
        )));
    }
    manager
        .resize(&id, size.cols, size.rows)
        .map_err(|error| ErrorResponse::from(pty_error(error)))?;
    lock(&CURRENT).insert(session_id.clone(), id.clone());
    let info = manager
        .info(&id)
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;
    Ok(Json(DataEnvelope::new(persistent_info(&info, &session_id))))
}

/// `DELETE /api/experimental/persistent-pty/:id`
pub async fn persistent_remove(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ErrorResponse> {
    let manager = require_pty(&state)?;
    let session_id = binding(&id)?;
    let info = manager
        .info(&id)
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;
    if info.running {
        let mut events = manager.subscribe();
        manager
            .terminate(&id)
            .map_err(|error| ErrorResponse::from(pty_error(error)))?;
        let _ = timeout(EXIT_WAIT, async {
            loop {
                match events.recv().await {
                    Ok(escape_pty::PtyEvent::Exited { id: event_id, .. }) if event_id == id => {
                        break;
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .await;
    }
    manager
        .remove(&id)
        .map_err(|error| ErrorResponse::from(pty_error(error)))?;
    lock(&BINDINGS).remove(&id);
    {
        let mut current = lock(&CURRENT);
        if current.get(&session_id).is_some_and(|value| value == &id) {
            current.remove(&session_id);
        }
    }
    let directory = session_directory(&state, &session_id).await.map_or_else(
        || state.directory().to_string_lossy().into_owned(),
        |path| path.to_string_lossy().into_owned(),
    );
    let mut event = EventEnvelope::now(
        "persistent-pty.removed",
        json!({ "sessionID": session_id, "ptyID": id }),
    );
    event.location = Some(EventLocation { directory });
    state.publish(event);
    Ok(no_content())
}

/// `POST /api/experimental/persistent-pty/:id/connect-token`
pub async fn persistent_connect_token(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    if headers
        .get(TICKET_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some("1")
    {
        return Err(ErrorResponse::from(ApiError::new(
            403,
            "ForbiddenError",
            "Invalid persistent PTY connect token request",
        )));
    }
    let manager = require_pty(&state)?;
    binding(&id)?;
    if manager.info(&id).is_none() {
        return Err(ErrorResponse::from(pty_not_found(&id)));
    }
    let resolved = location::resolve(&state, &headers, None, None);
    let (ticket, expires_in) = state.tickets().issue(&id, &resolved.directory);
    Ok(Json(DataEnvelope::new(
        json!({ "ticket": ticket, "expires_in": expires_in }),
    )))
}

/// `GET /api/experimental/persistent-pty/:id/snapshot`
pub async fn persistent_snapshot(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let manager = require_pty(&state)?;
    let session_id = binding(&id)?;
    let info = manager
        .info(&id)
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;
    let text = manager
        .snapshot(&id, usize::from(info.rows))
        .map_err(|error| ErrorResponse::from(pty_error(error)))?;
    let replay = manager
        .replay(&id, None)
        .map_err(|error| ErrorResponse::from(pty_error(error)))?;
    let cursor = end_cursor(&text, info.cols, info.rows);
    Ok(Json(DataEnvelope::new(json!({
        "info": persistent_info(&info, &session_id),
        "text": text,
        "checkpoint": BASE64.encode(replay.bytes.as_ref()),
        "cursor": cursor,
    }))))
}
