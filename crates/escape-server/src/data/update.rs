//! HTTP control surface for GitHub Releases self-updates (`docs/36-self-update.md`).
//!
//! The server stays decoupled from `escape-cli`'s filesystem/process swapper
//! through the [`UpdateController`] trait attached to [`AppState`].

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use escape_types::ApiError;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::ErrorResponse;
use crate::state::AppState;

/// Apply request body accepted by `POST /api/update/apply`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateApplyRequest {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub drain_grace_seconds: Option<u64>,
}

/// Rollback request body accepted by `POST /api/update/rollback`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRollbackRequest {
    #[serde(default)]
    pub backup: Option<String>,
}

/// Unquarantine request body accepted by `POST /api/update/unquarantine`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateUnquarantineRequest {
    pub version: String,
}

/// Response payload returned by `POST /api/update/apply` / `rollback`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAccepted {
    pub update_id: String,
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
}

/// Host implementation of self-update operations (provided by `escape-cli`).
pub trait UpdateController: Send + Sync {
    fn status(&self) -> BoxFuture<'static, Value>;
    fn check(&self) -> BoxFuture<'static, Result<Value, String>>;
    fn apply(&self, req: UpdateApplyRequest) -> BoxFuture<'static, Result<UpdateAccepted, String>>;
    fn rollback(
        &self,
        req: UpdateRollbackRequest,
    ) -> BoxFuture<'static, Result<UpdateAccepted, String>>;
    fn unquarantine(&self, version: String) -> BoxFuture<'static, Result<Value, String>>;
}

pub(crate) type UpdateControllerBox = dyn UpdateController;

fn require_controller(
    state: &AppState,
) -> Result<std::sync::Arc<dyn UpdateController>, ErrorResponse> {
    state.update_controller().ok_or_else(|| {
        ErrorResponse::from(ApiError::new(
            503,
            "UpdateUnavailableError",
            "self-update service is not attached in this runtime",
        ))
    })
}

fn bad_request(message: String) -> ErrorResponse {
    ErrorResponse::from(ApiError::new(400, "UpdateError", message))
}

/// `GET /api/update/status`
pub async fn status(State(state): State<AppState>) -> Result<Response, ErrorResponse> {
    let controller = require_controller(&state)?;
    Ok(Json(json!({ "data": controller.status().await })).into_response())
}

/// `POST /api/update/check`
pub async fn check(State(state): State<AppState>) -> Result<Response, ErrorResponse> {
    let controller = require_controller(&state)?;
    let result = controller.check().await.map_err(bad_request)?;
    Ok(Json(json!({ "data": result })).into_response())
}

/// `POST /api/update/apply`
pub async fn apply(
    State(state): State<AppState>,
    body: Option<Json<UpdateApplyRequest>>,
) -> Result<Response, ErrorResponse> {
    let controller = require_controller(&state)?;
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let accepted = controller.apply(req).await.map_err(bad_request)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "data": accepted }))).into_response())
}

/// `POST /api/update/rollback`
pub async fn rollback(
    State(state): State<AppState>,
    body: Option<Json<UpdateRollbackRequest>>,
) -> Result<Response, ErrorResponse> {
    let controller = require_controller(&state)?;
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let accepted = controller.rollback(req).await.map_err(bad_request)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "data": accepted }))).into_response())
}

/// `POST /api/update/unquarantine`
pub async fn unquarantine(
    State(state): State<AppState>,
    Json(req): Json<UpdateUnquarantineRequest>,
) -> Result<Response, ErrorResponse> {
    let controller = require_controller(&state)?;
    let result = controller
        .unquarantine(req.version)
        .await
        .map_err(bad_request)?;
    Ok(Json(json!({ "data": result })).into_response())
}

/// Mount self-update HTTP routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/update/status", get(status))
        .route("/api/update/check", post(check))
        .route("/api/update/apply", post(apply))
        .route("/api/update/rollback", post(rollback))
        .route("/api/update/unquarantine", post(unquarantine))
}
