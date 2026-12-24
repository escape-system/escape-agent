//! Experimental observer audit routes.
//!
//! Repairs are durable rows, so they are returned even when no observer engine
//! is attached (`enabled: false`). Engine-only fields (`model`, `activeStrips`,
//! `budget`) are included only when the engine is present; the audit never
//! fabricates counters.
//!
//! `POST /observer/check` forwards to the runtime's `request_goal_check`; it
//! answers `204` only after the engine ran, and `503` when either the session
//! runtime or its observer binding is missing.

use axum::Json;
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::response::Response;
use axum::routing::{get, post};
use escape_types::ApiError;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::{
    no_content, query_error, require_session_root, require_store, runtime_error,
    runtime_unavailable, schema_error,
};
use crate::error::ErrorResponse;

/// `data::observer` route table.
///
/// The caller merges this into the protected router; it is not an
/// `AppState`-owning router by itself.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/experimental/observer", get(audit))
        .route("/api/experimental/observer/check", post(check))
        .route("/api/experimental/observer/reset", post(reset_budget))
        .route("/api/experimental/observer/repairs", get(repairs))
}

/// `GET /api/experimental/observer?sessionID=`
#[derive(Debug, Deserialize)]
pub struct SessionParams {
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
}

/// `GET /api/experimental/observer/repairs?sessionID=&limit=`
#[derive(Debug, Default, Deserialize)]
pub struct RepairsParams {
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    limit: Option<usize>,
}

/// `POST /api/experimental/observer/check`
#[derive(Debug, Deserialize)]
pub struct CheckBody {
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
}

/// `GET /api/experimental/observer?sessionID=`
pub async fn audit(
    State(state): State<AppState>,
    params: Result<Query<SessionParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let session_id = require_session(params.session_id)?;
    let root = require_session_root(&state, &session_id).await?;
    let store = require_store(&state)?;

    let mut data = Map::new();
    let repairs = store.list_repairs(&root, 20).await?;
    match state.observer() {
        Some(engine) => {
            let config = engine.config();
            data.insert("enabled".to_owned(), Value::Bool(config.enabled));
            if let Some(model) = engine.resolved_model() {
                data.insert("model".to_owned(), Value::String(model));
            }
            data.insert(
                "activeStrips".to_owned(),
                json!(engine.registry().active(&root).len()),
            );
            data.insert("budget".to_owned(), budget_value(&engine.budget(&root)));
        }
        None => {
            data.insert("enabled".to_owned(), Value::Bool(false));
        }
    }
    data.insert("repairs".to_owned(), Value::Array(repairs));
    Ok(Json(json!({ "data": data })))
}

/// `GET /api/experimental/observer/repairs?sessionID=&limit=`
pub async fn repairs(
    State(state): State<AppState>,
    params: Result<Query<RepairsParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let session_id = require_session(params.session_id)?;
    let root = require_session_root(&state, &session_id).await?;
    let store = require_store(&state)?;
    let limit = params.limit.unwrap_or(20).min(500);
    let items = store.list_repairs(&root, limit).await?;
    Ok(Json(json!({ "data": items })))
}

/// `POST /api/experimental/observer/check`
///
/// The session is resolved to its root first, so an unknown session is a
/// `404` even when no runtime is attached. The runtime then runs one forced
/// observer pass; a runtime without an observer binding is the documented
/// `503`, and a successful run is a bare `204`.
pub async fn check(
    State(state): State<AppState>,
    body: Result<Json<CheckBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let session_id = require_session(body.session_id)?;
    let root = require_session_root(&state, &session_id).await?;
    let runtime = state
        .runtime()
        .ok_or_else(|| ErrorResponse::from(runtime_unavailable()))?;

    runtime.request_goal_check(&root).await.map_err(|error| {
        ErrorResponse::from(match error {
            // `request_goal_check` only reports `Config` when no observer is
            // bound; the route must not claim a check happened.
            escape_runtime::RuntimeError::Config(message) => ApiError::service_unavailable(message),
            other => runtime_error(other),
        })
    })?;
    Ok(no_content())
}

/// `POST /api/experimental/observer/reset`
///
/// Clears the in-memory sliding repair budget and escalation latch for the
/// session tree's root and returns the refreshed budget snapshot.
pub async fn reset_budget(
    State(state): State<AppState>,
    body: Result<Json<CheckBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let session_id = require_session(body.session_id)?;
    let root = require_session_root(&state, &session_id).await?;
    let engine = state.observer().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable("observer is not attached"))
    })?;
    let budget = engine.reset_budget(&root);
    let mut directory = state.directory().to_string_lossy().into_owned();
    if let Some(runtime) = state.runtime() {
        let mut sessions = vec![root.clone()];
        if let Some(store) = state.store() {
            if let Ok(Some(session)) = store.get_session(&root).await
                && let Some(dir) = session
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .filter(|dir| !dir.is_empty())
            {
                dir.clone_into(&mut directory);
            }
            if let Ok(nodes) = store.session_tree(&root, 500).await {
                for node in nodes {
                    if !sessions.iter().any(|s| s == &node.id) {
                        sessions.push(node.id);
                    }
                }
            }
        }
        let mut call_ids: Vec<String> = engine
            .registry()
            .active(&root)
            .into_iter()
            .map(|s| s.tool_call_id)
            .collect();
        for strip in engine.registry().recent(&root, 32) {
            if !call_ids.iter().any(|c| c == &strip.tool_call_id) {
                call_ids.push(strip.tool_call_id);
            }
        }
        runtime.clear_liveness_ladder_for(&sessions, &call_ids);
    } else if let Some(store) = state.store()
        && let Ok(Some(session)) = store.get_session(&root).await
        && let Some(dir) = session
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .filter(|dir| !dir.is_empty())
    {
        dir.clone_into(&mut directory);
    }
    let budget_json = budget_value(&budget);
    let mut envelope = escape_types::EventEnvelope::now(
        "observer.reset",
        json!({
            "rootID": root,
            "budget": budget_json,
        }),
    );
    envelope.location = Some(escape_types::EventLocation { directory });
    let _ = state.bus().send(std::sync::Arc::new(envelope));
    Ok(Json(json!({
        "data": {
            "rootID": root,
            "budget": budget_json,
        }
    })))
}

/// `budget` field of the observer audit.
///
/// `BudgetState` is a flat struct of `u32`/`String`/`bool`/`Vec` fields, so a
/// serde round trip cannot fail; building the object directly removes the old
/// `to_value(..).unwrap_or(Value::Null)` fallback, which would have put `null`
/// under an object-shaped key. The field names and order are the serde ones, so
/// the projection is byte-identical to the old serialization (a unit test pins
/// that against `serde_json::to_value`).
fn budget_value(budget: &escape_observer::BudgetState) -> Value {
    let mut map = Map::new();
    map.insert("root_used".to_owned(), json!(budget.root_used));
    map.insert("root_limit".to_owned(), json!(budget.root_limit));
    map.insert(
        "targets".to_owned(),
        Value::Array(
            budget
                .targets
                .iter()
                .map(|target| {
                    json!({
                        "target": target.target,
                        "used": target.used,
                        "limit": target.limit,
                    })
                })
                .collect(),
        ),
    );
    map.insert("exhausted".to_owned(), json!(budget.exhausted));
    map.insert(
        "target_exhausted".to_owned(),
        json!(budget.target_exhausted),
    );
    map.insert("window_ms".to_owned(), json!(budget.window_ms));
    if let Some(next_reset_ms) = budget.next_reset_ms {
        map.insert("next_reset_ms".to_owned(), json!(next_reset_ms));
    }
    Value::Object(map)
}

fn require_session(session_id: Option<String>) -> Result<String, ErrorResponse> {
    session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("sessionID is required").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use escape_observer::{BudgetState, TargetBudget};

    fn target(target: &str, used: u32, limit: u32) -> TargetBudget {
        TargetBudget {
            target: target.to_owned(),
            used,
            limit,
        }
    }

    /// T13: the hand-built projection must be identical to what serde produces
    /// for the same state. The old code was `to_value(..).unwrap_or(Null)`, so
    /// this pins both the field names and their order against `Serialize`, and
    /// proves the `Null` fallback can never appear under `budget`.
    #[test]
    fn budget_value_is_identical_to_serde_serialization() {
        let states = [
            BudgetState {
                root_used: 3,
                root_limit: 12,
                targets: vec![target("writer", 2, 5), target("tester", 1, 5)],
                exhausted: false,
                target_exhausted: false,
                window_ms: 600_000,
                next_reset_ms: Some(420_000),
            },
            // Empty `targets` is the shape a fresh root reports.
            BudgetState {
                root_used: 0,
                root_limit: 12,
                targets: Vec::new(),
                exhausted: false,
                target_exhausted: false,
                window_ms: 600_000,
                next_reset_ms: None,
            },
            // Exhausted, with a target at its limit.
            BudgetState {
                root_used: 12,
                root_limit: 12,
                targets: vec![target("writer", 5, 5)],
                exhausted: true,
                target_exhausted: true,
                window_ms: 600_000,
                next_reset_ms: Some(12_000),
            },
        ];
        for state in states {
            let projected = budget_value(&state);
            let serialized = serde_json::to_value(&state).expect("BudgetState serializes");
            assert_eq!(projected, serialized, "value drift for {state:?}");
            // `preserve_order` is on in this build, so equal text also pins order.
            assert_eq!(
                projected.to_string(),
                serialized.to_string(),
                "byte drift for {state:?}"
            );
            assert_ne!(projected, Value::Null);
        }
    }
}
