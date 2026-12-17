//! Active wait snapshot for one session.

use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};

use crate::AppState;
use crate::data::{require_store, runtime_unavailable, session_not_found};
use crate::error::ErrorResponse;

/// `GET /api/session/:sid/waits`
pub async fn waits(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    let waits = runtime.waits_snapshot(&session_id);
    Ok(Json(json!({ "waits": waits })))
}
