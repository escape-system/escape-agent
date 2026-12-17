//! Runtime control: interrupt and detach to background.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde_json::{Value, json};

use super::bodies::InterruptParams;
use crate::AppState;
use crate::data::{
    no_content, query_error, require_store, runtime_error, runtime_unavailable, session_not_found,
};
use crate::error::ErrorResponse;

/// `POST /api/session/:sid/interrupt`
pub async fn interrupt(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    params: Result<Query<InterruptParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let Some(runtime) = state.runtime() else {
        return Ok(Json(json!({ "interrupted": false })));
    };
    let interrupted = runtime
        .interrupt(&session_id)
        .await
        .map_err(runtime_error)?;
    Ok(Json(json!({ "interrupted": interrupted })))
}

/// `POST /api/session/:sid/background`
pub async fn background(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    // Detach every backgroundable foreground wait of this session through the
    // Wait Manager. Foreground shell and subagent waits return `status:
    // running` immediately while the job/child continues and settles the wait
    // on its real terminal state. A session with no active wait is a no-op
    // 204; repeated calls are idempotent.
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    runtime
        .request_background(&session_id)
        .map_err(runtime_error)?;
    Ok(no_content())
}
