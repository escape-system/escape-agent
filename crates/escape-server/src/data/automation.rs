//! Experimental automation routes backed by [`escape_runtime::AutomationService`].
//!
//! Legacy `/api/experimental/schedule` routes remain in [`crate::data::schedule`]
//! for compatibility; `escape-cli` runs [`AutomationService`] as the single
//! scheduler so migrated schedule rows never double-fire.
//!
//! Routes (mounted under the protected JSON router):
//! - `POST /api/experimental/automation`
//! - `GET /api/experimental/automation?sessionID=&directory=`
//! - `GET /api/experimental/automation/{id}`
//! - `PATCH /api/experimental/automation/{id}`
//! - `POST /api/experimental/automation/{id}/pause`
//! - `POST /api/experimental/automation/{id}/resume`
//! - `POST /api/experimental/automation/{id}/run`
//! - `DELETE /api/experimental/automation/{id}`
//! - `GET /api/experimental/automation/{id}/runs?limit=`

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use escape_runtime::{AutomationError, AutomationService};
use escape_types::{
    ApiError, AutomationCreateInput, AutomationId, AutomationPatchInput, SessionId,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::data::{location, no_content, query_error, schema_error};
use crate::error::ErrorResponse;

const DEFAULT_RUNS_LIMIT: usize = 50;
const MAX_RUNS_LIMIT: usize = 100;

/// The automation routes, mounted under the protected JSON router.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/experimental/automation", post(create).get(list))
        .route(
            "/api/experimental/automation/{id}",
            get(read).patch(patch).delete(remove),
        )
        .route("/api/experimental/automation/{id}/pause", post(pause))
        .route("/api/experimental/automation/{id}/resume", post(resume))
        .route("/api/experimental/automation/{id}/run", post(run))
        .route("/api/experimental/automation/{id}/runs", get(runs))
}

/// `GET /api/experimental/automation?sessionID=&directory=`
#[derive(Debug, Default, Deserialize)]
pub struct ListParams {
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    directory: Option<String>,
}

/// `GET /api/experimental/automation/{id}/runs?limit=`
#[derive(Debug, Default, Deserialize)]
pub struct RunsParams {
    limit: Option<usize>,
}

fn require_automations(state: &AppState) -> Result<Arc<AutomationService>, ApiError> {
    state
        .automations()
        .ok_or_else(|| ApiError::service_unavailable("automation service not available"))
}

fn automation_error(error: AutomationError) -> ApiError {
    let name = error.error_name();
    match error {
        AutomationError::InvalidRequest(message) => ApiError::new(400, name, message),
        AutomationError::NotFound(id) => {
            ApiError::not_found(name, format!("Automation not found: {id}"))
                .with("automationID", json!(id))
        }
        AutomationError::SessionNotFound(id) => {
            ApiError::not_found(name, format!("Session not found: {id}"))
                .with("sessionID", json!(id))
        }
        AutomationError::Forbidden(message) => ApiError::new(403, name, message),
        AutomationError::Disabled => ApiError::new(403, name, "automations are disabled"),
        other @ (AutomationError::Store(_) | AutomationError::Internal(_)) => {
            tracing::error!(error = %other, "automation request failed");
            ApiError::internal("Internal error")
        }
    }
}

/// `POST /api/experimental/automation`
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<AutomationCreateInput>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(mut input) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let service = require_automations(&state)?;
    if input.session_id.is_none()
        && input
            .directory
            .as_deref()
            .is_none_or(|dir| dir.trim().is_empty())
    {
        input.directory = Some(
            location::resolve_async(&state, &headers, None, None)
                .await
                .directory,
        );
    }
    let created = service
        .create(input, None)
        .await
        .map_err(automation_error)?;
    Ok(Json(json!({ "data": created })))
}

/// `GET /api/experimental/automation?sessionID=&directory=`
pub async fn list(
    State(state): State<AppState>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let service = require_automations(&state)?;
    let session_id = params
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(SessionId::from_wire);
    let directory = params
        .directory
        .as_deref()
        .map(str::trim)
        .filter(|dir| !dir.is_empty());
    if let Some(dir) = directory
        && !service.enabled(dir)
    {
        return Ok(Json(json!({ "data": [] })));
    }
    let mut rows = service
        .list(None, session_id.as_ref(), directory)
        .await
        .map_err(automation_error)?;
    rows.retain(|info| service.enabled(&info.directory));
    Ok(Json(json!({ "data": rows })))
}

/// `GET /api/experimental/automation/{id}`
pub async fn read(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let service = require_automations(&state)?;
    let id = AutomationId::from_wire(id);
    let info = service.get(&id, None).await.map_err(automation_error)?;
    Ok(Json(json!({ "data": info })))
}

/// `PATCH /api/experimental/automation/{id}`
pub async fn patch(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<AutomationPatchInput>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(input) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let service = require_automations(&state)?;
    let id = AutomationId::from_wire(id);
    let info = service.patch(&id, input).await.map_err(automation_error)?;
    Ok(Json(json!({ "data": info })))
}

/// `POST /api/experimental/automation/{id}/pause`
pub async fn pause(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let service = require_automations(&state)?;
    let id = AutomationId::from_wire(id);
    let info = service.pause(&id).await.map_err(automation_error)?;
    Ok(Json(json!({ "data": info })))
}

/// `POST /api/experimental/automation/{id}/resume`
pub async fn resume(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let service = require_automations(&state)?;
    let id = AutomationId::from_wire(id);
    let info = service.resume(&id).await.map_err(automation_error)?;
    Ok(Json(json!({ "data": info })))
}

/// `POST /api/experimental/automation/{id}/run`
pub async fn run(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let service = require_automations(&state)?;
    let id = AutomationId::from_wire(id);
    let info = service.run_now(&id).await.map_err(automation_error)?;
    Ok(Json(json!({ "data": info })))
}

/// `DELETE /api/experimental/automation/{id}`
pub async fn remove(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let service = require_automations(&state)?;
    let id = AutomationId::from_wire(id);
    service.remove(&id).await.map_err(automation_error)?;
    Ok(no_content())
}

/// `GET /api/experimental/automation/{id}/runs?limit=`
pub async fn runs(
    Path(id): Path<String>,
    State(state): State<AppState>,
    params: Result<Query<RunsParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    if params.limit == Some(0) {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "SchemaError",
            "limit must be positive",
        )));
    }
    let service = require_automations(&state)?;
    let id = AutomationId::from_wire(id);
    let limit = params
        .limit
        .unwrap_or(DEFAULT_RUNS_LIMIT)
        .min(MAX_RUNS_LIMIT);
    let records = service.runs(&id, limit).await.map_err(automation_error)?;
    Ok(Json(json!({ "data": records })))
}
