//! Unified `/api/agents` & `/api/agents/{id}/*` control-plane routes backed by
//! [`escape_antigravity::acp::ExternalAgentHub`].
//!
//! Discovery probes only local `PATH` binaries (plus live attached drivers).
//! It never reads or scrapes vendor OAuth tokens and never performs implicit
//! network fetches.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::routing::{get, post};
use escape_antigravity::acp::{
    AcpSessionPolicy, ExternalAgentDriver, PromptAttachment, builtin_external_agents,
    discover_external_agents, probe_external_agent,
};
use escape_types::{ApiError, DataEnvelope, ExternalAgentStatus};
use serde::Deserialize;
use serde_json::{Value, json};

use super::map_driver_error;
use crate::AppState;
use crate::data::{no_content, query_error, schema_error};
use crate::error::ErrorResponse;

#[derive(Debug, Default, Deserialize)]
struct SessionsQuery {
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewSessionBody {
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    mode_id: Option<String>,
    #[serde(default)]
    system_prompt_append: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptBody {
    #[serde(default)]
    text: String,
    #[serde(default)]
    attachments: Vec<PromptAttachment>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigBody {
    config_id: String,
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModeBody {
    mode_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionReplyBody {
    #[serde(default)]
    option_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct QuestionReplyBody {
    #[serde(default)]
    answers: Option<BTreeMap<String, Vec<String>>>,
}

/// Generic external-agent control-plane routes, merged into the protected API router.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/agents", get(list_agents))
        .route("/api/agents/{id}", get(get_agent))
        .route(
            "/api/agents/{id}/sessions",
            get(list_sessions).post(new_session),
        )
        .route("/api/agents/{id}/sessions/{sid}/prompt", post(send_prompt))
        .route(
            "/api/agents/{id}/sessions/{sid}/cancel",
            post(cancel_prompt),
        )
        .route(
            "/api/agents/{id}/sessions/{sid}/config",
            post(set_session_config),
        )
        .route(
            "/api/agents/{id}/sessions/{sid}/mode",
            post(set_session_mode),
        )
        .route("/api/agents/{id}/sessions/{sid}/close", post(close_session))
        .route(
            "/api/agents/{id}/permissions/{rid}/reply",
            post(reply_permission),
        )
        .route(
            "/api/agents/{id}/questions/{rid}/reply",
            post(reply_question),
        )
        .merge(super::lifecycle_routes::routes())
}

fn require_driver(
    state: &AppState,
    id: &str,
) -> Result<Arc<dyn ExternalAgentDriver>, ErrorResponse> {
    state.external_agents().get(id).ok_or_else(|| {
        ApiError::not_found(
            "ExternalAgentNotFoundError",
            format!("External agent runtime is not attached: {id}"),
        )
        .into()
    })
}

/// `GET /api/agents`
async fn list_agents(
    State(state): State<AppState>,
) -> Json<DataEnvelope<Vec<ExternalAgentStatus>>> {
    let hub = state.external_agents();
    let mut statuses = hub.discover_all().await;
    if statuses.is_empty() {
        statuses = discover_external_agents(state.antigravity_acp().map(Arc::as_ref), None).await;
    } else {
        // Surface any built-in descriptors not yet registered in the hub honestly.
        let registered: std::collections::BTreeSet<String> =
            statuses.iter().map(|s| s.descriptor.id.clone()).collect();
        let extras: Vec<_> = builtin_external_agents()
            .into_iter()
            .filter(|desc| !registered.contains(&desc.id))
            .collect();
        if !extras.is_empty() {
            let acp = state.antigravity_acp().map(Arc::as_ref);
            let extra_statuses = futures_util::future::join_all(
                extras
                    .into_iter()
                    .map(|desc| probe_external_agent(desc, acp, None)),
            )
            .await;
            statuses.extend(extra_statuses);
        }
    }
    Json(DataEnvelope::new(statuses))
}

/// `GET /api/agents/{id}`
async fn get_agent(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentStatus>>, ErrorResponse> {
    if let Some(driver) = state.external_agents().get(&id) {
        let mut status = driver.status().await;
        state.external_agents().enrich_status(&mut status);
        return Ok(Json(DataEnvelope::new(status)));
    }
    let descriptor = builtin_external_agents()
        .into_iter()
        .find(|item| item.id == id || item.provider_id == id)
        .ok_or_else(|| {
            ApiError::not_found(
                "ExternalAgentNotFoundError",
                format!("Unknown external agent: {id}"),
            )
        })?;
    let mut status =
        probe_external_agent(descriptor, state.antigravity_acp().map(Arc::as_ref), None).await;
    state.external_agents().enrich_status(&mut status);
    Ok(Json(DataEnvelope::new(status)))
}

/// `GET /api/agents/{id}/sessions`
async fn list_sessions(
    Path(id): Path<String>,
    State(state): State<AppState>,
    query: Result<Query<SessionsQuery>, QueryRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Query(query) = query.map_err(|err| ErrorResponse::from(query_error(err)))?;
    let driver = require_driver(&state, &id)?;
    let cwd = query.cwd.map(PathBuf::from);
    let sessions = driver
        .list_sessions(cwd.as_deref())
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(json!({ "sessions": sessions }))))
}

/// `POST /api/agents/{id}/sessions`
async fn new_session(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<NewSessionBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let driver = require_driver(&state, &id)?;
    let cwd = body
        .cwd
        .map_or_else(|| state.directory().to_path_buf(), PathBuf::from);
    let session = driver
        .new_session(
            &cwd,
            body.mode_id.as_deref(),
            body.system_prompt_append.as_deref(),
            AcpSessionPolicy::default(),
        )
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(session))))
}

/// `POST /api/agents/{id}/sessions/{sid}/prompt`
async fn send_prompt(
    Path((id, sid)): Path<(String, String)>,
    State(state): State<AppState>,
    body: Result<Json<PromptBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let driver = require_driver(&state, &id)?;
    let outcome = driver
        .send_prompt(&sid, &body.text, &body.attachments)
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(outcome))))
}

/// `POST /api/agents/{id}/sessions/{sid}/cancel`
async fn cancel_prompt(
    Path((id, sid)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let driver = require_driver(&state, &id)?;
    driver
        .cancel_prompt(&sid)
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(no_content())
}

/// `POST /api/agents/{id}/sessions/{sid}/config`
async fn set_session_config(
    Path((id, sid)): Path<(String, String)>,
    State(state): State<AppState>,
    body: Result<Json<ConfigBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let driver = require_driver(&state, &id)?;
    let session = driver
        .set_session_config(&sid, &body.config_id, &body.value)
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(session))))
}

/// `POST /api/agents/{id}/sessions/{sid}/mode`
async fn set_session_mode(
    Path((id, sid)): Path<(String, String)>,
    State(state): State<AppState>,
    body: Result<Json<ModeBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let driver = require_driver(&state, &id)?;
    let session = driver
        .set_session_mode(&sid, &body.mode_id)
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(session))))
}

/// `POST /api/agents/{id}/sessions/{sid}/close`
async fn close_session(
    Path((id, sid)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let driver = require_driver(&state, &id)?;
    driver
        .close_session(&sid)
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(no_content())
}

/// `POST /api/agents/{id}/permissions/{rid}/reply`
async fn reply_permission(
    Path((id, rid)): Path<(String, String)>,
    State(state): State<AppState>,
    body: Result<Json<PermissionReplyBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let driver = require_driver(&state, &id)?;
    driver
        .reply_permission(&rid, body.option_id.as_deref())
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(no_content())
}

/// `POST /api/agents/{id}/questions/{rid}/reply`
async fn reply_question(
    Path((id, rid)): Path<(String, String)>,
    State(state): State<AppState>,
    body: Result<Json<QuestionReplyBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let driver = require_driver(&state, &id)?;
    driver
        .reply_question(&rid, body.answers)
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(no_content())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    #[tokio::test]
    async fn lists_builtin_agents_and_returns_404_for_unknown() {
        let state = AppState::new(
            escape_types::ServerInfo {
                version: "0.0.0-test".to_owned(),
                pid: 1,
                hostname: Some("127.0.0.1".to_owned()),
                urls: Vec::new(),
                paths: escape_types::ServerPaths {
                    tmp: std::env::temp_dir().to_string_lossy().into_owned(),
                },
                capabilities: None,
            },
            None,
            std::env::temp_dir(),
        );
        let app = routes().with_state(state);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/agents")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        let list = json["data"].as_array().expect("data array");
        assert!(
            list.iter()
                .any(|item| item["descriptor"]["id"] == "antigravity-acp")
        );
        assert!(
            list.iter()
                .any(|item| item["descriptor"]["id"] == "claude-acp")
        );
        assert!(
            list.iter()
                .any(|item| item["descriptor"]["id"] == "codex-acp")
        );
        assert!(
            list.iter()
                .any(|item| item["descriptor"]["id"] == "gemini-cli")
        );
        assert!(
            list.iter()
                .any(|item| item["descriptor"]["id"] == "copilot-acp")
        );
        assert!(!String::from_utf8_lossy(&bytes).contains("null"));

        let missing = app
            .oneshot(
                Request::builder()
                    .uri("/api/agents/nonexistent-agent")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }
}
