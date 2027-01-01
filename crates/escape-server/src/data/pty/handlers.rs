//! HTTP handlers for `/api/pty`.

use std::path::PathBuf;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use escape_pty::{CreatePty, PtyEvent};
use escape_types::{ApiError, LocationEnvelope};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::timeout;

use crate::AppState;
use crate::data::location;
use crate::data::session::LocationQuery;
use crate::data::{no_content, query_error, schema_error};
use crate::error::ErrorResponse;

use super::types::{CreatePayload, UpdatePayload};
use super::wire::{envelope, info_value, map_error, owned_by, pty_not_found, publish, require_pty};

/// How long `DELETE` waits for the child to exit before removing it anyway.
const EXIT_WAIT: Duration = Duration::from_secs(3);

const TICKET_HEADER: &str = "x-escape-ticket";

/// `GET /api/pty`
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let manager = require_pty(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let data: Vec<Value> = manager
        .list()
        .iter()
        .filter(|info| owned_by(info, &resolved))
        .map(info_value)
        .collect();
    Ok(envelope(&resolved, json!(data)))
}

/// `POST /api/pty`
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<CreatePayload>, JsonRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let Json(payload) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let manager = require_pty(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let (cols, rows) = payload.size.map_or((80, 24), |size| (size.cols, size.rows));
    if cols == 0 || rows == 0 {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "SchemaError",
            "pty size rows and cols must be positive",
        )));
    }
    let cwd = payload
        .cwd
        .filter(|value| !value.is_empty())
        .map_or_else(|| resolved.path(), PathBuf::from);
    let info = manager
        .create(CreatePty {
            id: payload.id,
            shell: payload.command,
            args: payload.args,
            cwd,
            location: Some(resolved.path()),
            env: payload.env,
            env_remove: Vec::new(),
            cols,
            rows,
            title: payload.title,
        })
        .map_err(|error| ErrorResponse::from(map_error(error)))?;
    let value = info_value(&info);
    publish(&state, "pty.created", json!({ "info": value }), &resolved);
    Ok(envelope(&resolved, value))
}

/// `GET /api/pty/:id`
pub async fn get(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let manager = require_pty(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let info = manager
        .info(&id)
        .filter(|info| owned_by(info, &resolved))
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;
    Ok(envelope(&resolved, info_value(&info)))
}

/// `PUT /api/pty/:id`
pub async fn update(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<UpdatePayload>, JsonRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let Json(payload) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let manager = require_pty(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    if !manager
        .info(&id)
        .is_some_and(|info| owned_by(&info, &resolved))
    {
        return Err(ErrorResponse::from(pty_not_found(&id)));
    }

    let mut changed = false;
    if let Some(title) = payload.title {
        manager
            .set_title(&id, &title)
            .map_err(|error| ErrorResponse::from(map_error(error)))?;
        changed = true;
    }

    if let Some(size) = payload.size {
        if size.cols == 0 || size.rows == 0 {
            return Err(ErrorResponse::from(ApiError::new(
                400,
                "SchemaError",
                "pty size rows and cols must be positive",
            )));
        }
        manager
            .resize(&id, size.cols, size.rows)
            .map_err(|error| ErrorResponse::from(map_error(error)))?;
        changed = true;
    }

    let info = manager
        .info(&id)
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;
    let value = info_value(&info);
    if changed {
        publish(&state, "pty.updated", json!({ "info": value }), &resolved);
    }
    Ok(envelope(&resolved, value))
}

/// `DELETE /api/pty/:id`
pub async fn remove(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let manager = require_pty(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let entry = manager
        .info(&id)
        .filter(|info| owned_by(info, &resolved))
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;

    let mut exit = entry.exit;
    if entry.running {
        // Subscribe before signalling so an immediate exit cannot be missed.
        let mut events = manager.subscribe();
        manager
            .terminate(&id)
            .map_err(|error| ErrorResponse::from(map_error(error)))?;
        let observed = timeout(EXIT_WAIT, async {
            loop {
                match events.recv().await {
                    Ok(PtyEvent::Exited { id: event_id, exit }) if event_id == id => return exit,
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return None,
                }
            }
        })
        .await
        .ok()
        .flatten();
        exit = observed.or_else(|| manager.info(&id).and_then(|info| info.exit));
    }

    manager
        .remove(&id)
        .map_err(|error| ErrorResponse::from(map_error(error)))?;
    publish(
        &state,
        "pty.exited",
        json!({ "id": id, "exitCode": exit }),
        &resolved,
    );
    publish(&state, "pty.deleted", json!({ "id": id }), &resolved);
    Ok(no_content())
}

/// `POST /api/pty/:id/connect-token`
pub async fn connect_token(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    if headers
        .get(TICKET_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some("1")
    {
        return Err(ErrorResponse::from(ApiError::new(
            403,
            "ForbiddenError",
            "Invalid PTY connect token request",
        )));
    }
    let manager = require_pty(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let info = manager
        .info(&id)
        .filter(|info| owned_by(info, &resolved))
        .ok_or_else(|| ErrorResponse::from(pty_not_found(&id)))?;
    // The ticket is bound to the terminal's stored location, never the caller's.
    let Some(location) = &info.location else {
        return Err(ErrorResponse::from(pty_not_found(&id)));
    };
    let directory = location.to_string_lossy();
    let (ticket, expires_in) = state.tickets().issue(&id, directory.as_ref());
    Ok(envelope(
        &resolved,
        json!({ "ticket": ticket, "expires_in": expires_in }),
    ))
}
