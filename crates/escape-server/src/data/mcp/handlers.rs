//! HTTP handlers for the MCP status and lifecycle routes.

use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use escape_mcp::McpError;
use escape_types::{ApiError, EventEnvelope, EventLocation, LocationEnvelope};
use serde_json::{Value, json};

use crate::AppState;
use crate::data::location::{self, RequestLocation};
use crate::data::query_error;
use crate::data::session::LocationQuery;
use crate::error::ErrorResponse;

use super::manager::McpManager;

/// Event published whenever a server's connection status changes.
pub const STATUS_EVENT: &str = "mcp.status.changed";

fn require_manager(state: &AppState) -> Result<&Arc<McpManager>, ApiError> {
    state
        .mcp()
        .ok_or_else(|| ApiError::service_unavailable("MCP manager not attached"))
}

fn envelope(location: &RequestLocation, data: Value) -> Json<LocationEnvelope<Value>> {
    Json(LocationEnvelope::new(location.reference(), data))
}

fn server_not_found(name: &str) -> ApiError {
    ApiError::not_found(
        "McpServerNotFoundError",
        format!("MCP server not found: {name}"),
    )
    .with("server", json!(name))
}

fn mcp_error(error: McpError) -> ErrorResponse {
    match error {
        McpError::Config(message) => ApiError::bad_request(message).into(),
        McpError::NotFound(name) => server_not_found(&name).into(),
        error => ApiError::internal(format!("MCP config write failed: {error}")).into(),
    }
}

fn publish_status(state: &AppState, server: &str, status: &str) {
    let mut envelope =
        EventEnvelope::now(STATUS_EVENT, json!({"server": server, "status": status}));
    envelope.location = Some(EventLocation {
        directory: state.directory().to_string_lossy().into_owned(),
    });
    state.publish(envelope);
}

/// `GET /api/mcp`
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let manager = require_manager(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let rows = manager.snapshot().await;
    Ok(Json(LocationEnvelope::new(
        resolved.reference(),
        Value::Array(rows),
    )))
}

/// `GET /api/mcp/resource`
pub async fn resource(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let manager = require_manager(&state)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    Ok(envelope(&resolved, manager.resource_catalog().await))
}

/// `POST /api/experimental/mcp/:server/connect`
pub async fn connect(
    State(state): State<AppState>,
    AxumPath(server): AxumPath<String>,
) -> Result<Response, ErrorResponse> {
    let manager = require_manager(&state)?;
    match manager.connect(&server).await {
        Ok(_) => {
            publish_status(&state, &server, "connected");
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(error @ McpError::NotFound(_)) => {
            publish_status(&state, &server, "failed");
            Err(mcp_error(error))
        }
        Err(McpError::NotConnected { .. }) => {
            publish_status(&state, &server, "disabled");
            Err(ApiError::bad_request(format!("MCP server is disabled: {server}")).into())
        }
        Err(error) => {
            publish_status(&state, &server, "failed");
            Err(ApiError::new(502, "ProviderError", error.to_string()).into())
        }
    }
}

/// `POST /api/experimental/mcp/:server/disconnect`
pub async fn disconnect(
    State(state): State<AppState>,
    AxumPath(server): AxumPath<String>,
) -> Result<Response, ErrorResponse> {
    let manager = require_manager(&state)?;
    if manager.server(&server).is_none() {
        return Err(server_not_found(&server).into());
    }
    manager.disconnect(&server).await;
    publish_status(&state, &server, "disconnected");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `PUT /api/experimental/mcp/:server`
pub async fn put(
    State(state): State<AppState>,
    AxumPath(server): AxumPath<String>,
    Json(body): Json<Value>,
) -> Result<Response, ErrorResponse> {
    let manager = require_manager(&state)?;
    let Some(config) = body.get("config").cloned() else {
        return Err(ApiError::bad_request("missing required request field: config").into());
    };
    manager.put(&server, config).await.map_err(mcp_error)?;
    publish_status(&state, &server, "disconnected");
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /api/experimental/mcp/:server`
pub async fn delete(
    State(state): State<AppState>,
    AxumPath(server): AxumPath<String>,
) -> Result<Response, ErrorResponse> {
    let manager = require_manager(&state)?;
    if manager.delete(&server).await.map_err(mcp_error)? {
        publish_status(&state, &server, "removed");
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(server_not_found(&server).into())
    }
}
