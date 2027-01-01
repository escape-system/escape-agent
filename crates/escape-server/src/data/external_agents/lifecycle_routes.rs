//! Lifecycle control-plane routes for non-Antigravity external agents:
//! managed install/uninstall/cancel, official CLI sign-in flows, and isolated
//! profile management. Never reads or scrapes third-party OAuth tokens.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{delete, get, post};
use escape_antigravity::acp::{ExternalAgentLifecycleManager, builtin_external_agents};
use escape_types::{
    ANTIGRAVITY_ACP_PROVIDER_ID, ApiError, DataEnvelope, ExternalAgentAuthFlowState,
    ExternalAgentDescriptor, ExternalAgentInstallState, ExternalAgentProfileSummary,
    ExternalAgentUsageSnapshot,
};
use serde::Deserialize;

use super::map_driver_error;
use crate::AppState;
use crate::data::{no_content, schema_error};
use crate::error::ErrorResponse;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthStartBody {
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    device_code: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogoutBody {
    #[serde(default)]
    profile_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct AddProfileBody {
    label: String,
}

#[derive(Debug, Deserialize)]
struct AuthInputBody {
    data: String,
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/agents/{id}/install/status", get(install_status))
        .route("/api/agents/{id}/install", post(start_install))
        .route("/api/agents/{id}/install/cancel", post(cancel_install))
        .route("/api/agents/{id}/uninstall", post(uninstall_runtime))
        .route("/api/agents/{id}/auth/start", post(auth_start))
        .route("/api/agents/{id}/auth/status", get(auth_status))
        .route("/api/agents/{id}/auth/input", post(auth_input))
        .route("/api/agents/{id}/auth/cancel", post(auth_cancel))
        .route("/api/agents/{id}/auth/logout", post(auth_logout))
        .route("/api/agents/{id}/usage/refresh", post(refresh_usage))
        .route(
            "/api/agents/{id}/profiles",
            get(list_profiles).post(add_profile),
        )
        .route(
            "/api/agents/{id}/profiles/{pid}/select",
            post(select_profile),
        )
        .route("/api/agents/{id}/profiles/{pid}", delete(remove_profile))
}

fn require_lifecycle(
    state: &AppState,
    id: &str,
) -> Result<(Arc<ExternalAgentLifecycleManager>, ExternalAgentDescriptor), ErrorResponse> {
    if id == ANTIGRAVITY_ACP_PROVIDER_ID {
        return Err(ApiError::new(
            400,
            "InvalidRequestError",
            "Use /api/antigravity/acp/* to manage the Antigravity ACP runtime.",
        )
        .into());
    }
    let lifecycle = state.external_agents().lifecycle().ok_or_else(|| {
        ApiError::new(
            503,
            "ServiceUnavailableError",
            "External agent lifecycle manager is not configured.",
        )
    })?;
    let descriptor = if let Some(driver) = state.external_agents().get(id) {
        driver.descriptor().clone()
    } else {
        builtin_external_agents()
            .into_iter()
            .find(|item| item.id == id || item.provider_id == id)
            .ok_or_else(|| {
                ApiError::not_found(
                    "ExternalAgentNotFoundError",
                    format!("Unknown external agent: {id}"),
                )
            })?
    };
    Ok((lifecycle, descriptor))
}

async fn install_status(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentInstallState>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    Ok(Json(DataEnvelope::new(
        lifecycle.install_state(&descriptor),
    )))
}

async fn start_install(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentInstallState>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let started = lifecycle
        .start_install(descriptor)
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(started)))
}

async fn cancel_install(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentInstallState>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let next = lifecycle
        .cancel_install(&descriptor)
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(next)))
}

async fn uninstall_runtime(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentInstallState>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let removed = lifecycle
        .uninstall(&descriptor)
        .await
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(removed)))
}

async fn auth_start(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Option<Json<AuthStartBody>>,
) -> Result<Json<DataEnvelope<ExternalAgentAuthFlowState>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let payload = body.map(|Json(b)| b).unwrap_or_default();
    let started = lifecycle
        .start_auth(descriptor, payload.profile_id, payload.device_code)
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(started)))
}

async fn auth_status(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentAuthFlowState>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let st = lifecycle
        .auth_flow_state(&descriptor.id)
        .unwrap_or_else(ExternalAgentAuthFlowState::idle);
    Ok(Json(DataEnvelope::new(st)))
}

async fn auth_input(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<AuthInputBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    lifecycle
        .send_auth_input(&descriptor, &body.data)
        .map_err(|e| map_driver_error(&e))?;
    Ok(no_content())
}

async fn refresh_usage(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentUsageSnapshot>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let driver = state.external_agents().get(&id).ok_or_else(|| {
        ApiError::not_found(
            "ExternalAgentNotFoundError",
            format!("External agent runtime is not attached: {id}"),
        )
    })?;
    let usage = driver
        .refresh_usage()
        .await
        .map_err(|e| map_driver_error(&e))?;
    lifecycle.record_usage(&descriptor, usage.clone());
    Ok(Json(DataEnvelope::new(usage)))
}

async fn auth_cancel(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentAuthFlowState>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let next = lifecycle
        .cancel_auth(&descriptor)
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(next)))
}

async fn auth_logout(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Option<Json<LogoutBody>>,
) -> Result<Response, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let profile_id = body.and_then(|Json(b)| b.profile_id);
    lifecycle
        .logout(&descriptor, profile_id)
        .map_err(|e| map_driver_error(&e))?;
    Ok(no_content())
}

async fn list_profiles(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Vec<ExternalAgentProfileSummary>>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    Ok(Json(DataEnvelope::new(
        lifecycle.list_profiles(&descriptor.id),
    )))
}

async fn add_profile(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<AddProfileBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<ExternalAgentProfileSummary>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let created = lifecycle
        .add_profile(&descriptor, &body.label)
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(created)))
}

async fn select_profile(
    Path((id, pid)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<ExternalAgentProfileSummary>>, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    let selected = lifecycle
        .select_profile(&descriptor, &pid)
        .map_err(|e| map_driver_error(&e))?;
    Ok(Json(DataEnvelope::new(selected)))
}

async fn remove_profile(
    Path((id, pid)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let (lifecycle, descriptor) = require_lifecycle(&state, &id)?;
    lifecycle
        .remove_profile(&descriptor, &pid)
        .map_err(|e| map_driver_error(&e))?;
    Ok(no_content())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use escape_antigravity::acp::ExternalAgentHub;
    use tower::ServiceExt;

    fn test_state(root: std::path::PathBuf) -> AppState {
        let hub = Arc::new(ExternalAgentHub::new());
        let lifecycle = Arc::new(
            ExternalAgentLifecycleManager::new(root.clone())
                .with_npm_binary(None)
                .with_min_free_bytes(0),
        );
        hub.set_lifecycle(lifecycle);
        AppState::new(
            escape_types::ServerInfo {
                version: "0.0.0-test".to_owned(),
                pid: 1,
                hostname: Some("127.0.0.1".to_owned()),
                urls: Vec::new(),
                paths: escape_types::ServerPaths {
                    tmp: root.to_string_lossy().into_owned(),
                },
                capabilities: None,
            },
            None,
            root,
        )
        .with_external_agents(hub)
    }

    #[tokio::test]
    async fn lifecycle_routes_manage_profiles_reject_antigravity_and_omit_nulls() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app = super::super::routes().with_state(test_state(dir.path().to_path_buf()));

        let agy = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/agents/antigravity-acp/install/status")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(agy.status(), StatusCode::BAD_REQUEST);

        let ins = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/agents/claude-acp/install/status")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(ins.status(), StatusCode::OK);
        let ins_bytes = axum::body::to_bytes(ins.into_body(), 1024 * 1024)
            .await
            .expect("bytes");
        assert!(!String::from_utf8_lossy(&ins_bytes).contains("null"));

        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/agents/claude-acp/profiles")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"label":"Work Profile"}"#))
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(created.status(), StatusCode::OK);
        let created_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(created.into_body(), 1024 * 1024)
                .await
                .expect("bytes"),
        )
        .expect("json");
        let pid = created_json["data"]["id"].as_str().expect("pid").to_owned();

        let listed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/agents/claude-acp/profiles")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(listed.status(), StatusCode::OK);
        let listed_json: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(listed.into_body(), 1024 * 1024)
                .await
                .expect("bytes"),
        )
        .expect("json");
        assert_eq!(listed_json["data"].as_array().expect("arr").len(), 1);

        let deleted = app
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/agents/claude-acp/profiles/{pid}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    }
}
