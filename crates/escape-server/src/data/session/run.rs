//! Runtime control: interrupt and detach to background.

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use escape_store::{MessageQuery, Order};
use escape_types::{ApiError, WaitStatus};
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
    // Wait Manager. The job or child keeps running, and the foreground tool
    // part becomes `completed` once the handoff is persisted. `204` is sent
    // only after that handoff is visible, so a client that reads the
    // transcript immediately does not observe the part still `running`.
    // A session with no active wait is a no-op 204; repeated calls are
    // idempotent.
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    let wait_ids: Vec<String> = runtime
        .waits_snapshot(&session_id)
        .into_iter()
        .filter(|wait| wait.status == WaitStatus::Foreground && wait.can_background)
        .map(|wait| wait.id.as_str().to_owned())
        .collect();
    runtime
        .request_background(&session_id)
        .map_err(runtime_error)?;
    if !wait_ids.is_empty() {
        settle_background_handoff(store, &session_id, &wait_ids).await?;
    }
    Ok(no_content())
}

/// Wait until each detached wait's tool part has left `running`.
async fn settle_background_handoff(
    store: &escape_store::Store,
    session_id: &str,
    wait_ids: &[String],
) -> Result<(), ErrorResponse> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if background_handoff_visible(store, session_id, wait_ids).await? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(ErrorResponse::from(ApiError::internal(
                "background handoff did not complete the foreground tool part",
            )));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn background_handoff_visible(
    store: &escape_store::Store,
    session_id: &str,
    wait_ids: &[String],
) -> Result<bool, ErrorResponse> {
    let mut cursor = None;
    let mut seen = vec![false; wait_ids.len()];
    loop {
        let page = store
            .list_messages(MessageQuery {
                session_id: session_id.to_owned(),
                limit: 200,
                // Active foreground waits live near the transcript tail.
                order: Order::Desc,
                cursor,
                kind: None,
            })
            .await?;
        for message in &page.items {
            let Some(parts) = message.get("content").and_then(Value::as_array) else {
                continue;
            };
            for part in parts {
                let Some(wait_id) = part
                    .pointer("/state/metadata/waitID")
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let Some(index) = wait_ids.iter().position(|id| id == wait_id) else {
                    continue;
                };
                let status = part.pointer("/state/status").and_then(Value::as_str);
                if matches!(status, Some("running" | "streaming")) {
                    return Ok(false);
                }
                seen[index] = true;
            }
        }
        if seen.iter().all(|found| *found) {
            return Ok(true);
        }
        match page.cursor.next {
            Some(next) => cursor = Some(next),
            None => return Ok(false),
        }
    }
}
