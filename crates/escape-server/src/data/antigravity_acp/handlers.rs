//! HTTP route handlers for `/api/antigravity/acp/*`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::Response;
use escape_antigravity::acp::{AntigravityAuthConfig, AntigravityAuthMethod, PromptAttachment};
use escape_types::DataEnvelope;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{map_acp_error, require_acp};
use crate::AppState;
use crate::data::{no_content, query_error, schema_error};
use crate::error::ErrorResponse;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuthStartBody {
    #[serde(default)]
    method: AntigravityAuthMethod,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    gcp_project: Option<String>,
    #[serde(default)]
    gcp_location: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CodeBody {
    code: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct CallbackBody {
    url: String,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SessionsQuery {
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewSessionBody {
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    mode_id: Option<String>,
    #[serde(default)]
    system_prompt_append: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptBody {
    #[serde(default)]
    text: String,
    #[serde(default)]
    attachments: Vec<PromptAttachment>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConfigBody {
    config_id: String,
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModeBody {
    mode_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PermissionReplyBody {
    #[serde(default)]
    option_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct QuestionReplyBody {
    #[serde(default)]
    answers: Option<BTreeMap<String, Vec<String>>>,
}

/// `GET /api/antigravity/acp/status`
pub(super) async fn get_status(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let status = acp.status().await;
    Ok(Json(DataEnvelope::new(json!(status))))
}

/// `POST /api/antigravity/acp/install`
pub(super) async fn install_runtime(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let installed = acp.install_runtime().await.map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(installed))))
}

/// `POST /api/antigravity/acp/uninstall`
pub(super) async fn uninstall_runtime(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let removed = acp
        .uninstall_runtime()
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(removed))))
}

/// `POST /api/antigravity/acp/auth/start`
pub(super) async fn auth_start(
    State(state): State<AppState>,
    body: Result<Json<AuthStartBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    let needs_gcp = matches!(
        body.method,
        AntigravityAuthMethod::OAuthBusiness | AntigravityAuthMethod::AgentPlatform
    );
    let clear_stale_gcp = !needs_gcp
        && (body.method == AntigravityAuthMethod::OAuthPersonal || body.api_key.is_some());
    if body.gcp_project.is_some() || body.gcp_location.is_some() || clear_stale_gcp {
        let cfg = AntigravityAuthConfig {
            auth_method: body.method,
            gcp_project: if needs_gcp {
                body.gcp_project.unwrap_or_default()
            } else {
                String::new()
            },
            gcp_location: if needs_gcp {
                body.gcp_location.unwrap_or_default()
            } else {
                String::new()
            },
            ..AntigravityAuthConfig::default()
        }
        .with_api_key(body.api_key.clone().unwrap_or_default());
        acp.configure_auth(cfg)
            .await
            .map_err(|e| map_acp_error(&e))?;
    }
    let flow = acp
        .start_auth(body.method, body.api_key)
        .await
        .map_err(|e| map_acp_error(&e))?;
    if !body.method.uses_browser() {
        state.publish(escape_types::EventEnvelope::now(
            "models-dev.refreshed",
            json!({}),
        ));
    }
    Ok(Json(DataEnvelope::new(json!(flow))))
}

/// `GET /api/antigravity/acp/auth/status`
pub(super) async fn auth_status(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let flow = acp.auth_flow_status().await;
    Ok(Json(DataEnvelope::new(json!(flow))))
}

/// `POST /api/antigravity/acp/auth/code`
pub(super) async fn auth_code(
    State(state): State<AppState>,
    body: Result<Json<CodeBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    let flow = acp
        .submit_auth_code(&body.code)
        .await
        .map_err(|e| map_acp_error(&e))?;
    state.publish(escape_types::EventEnvelope::now(
        "models-dev.refreshed",
        json!({}),
    ));
    Ok(Json(DataEnvelope::new(json!(flow))))
}

/// `POST /api/antigravity/acp/auth/callback`
pub(super) async fn auth_callback(
    State(state): State<AppState>,
    body: Result<Json<CallbackBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    let flow = acp
        .complete_auth_callback(&body.url)
        .await
        .map_err(|e| map_acp_error(&e))?;
    state.publish(escape_types::EventEnvelope::now(
        "models-dev.refreshed",
        json!({}),
    ));
    Ok(Json(DataEnvelope::new(json!(flow))))
}

/// `POST /api/antigravity/acp/auth/cancel`
pub(super) async fn auth_cancel(State(state): State<AppState>) -> Result<Response, ErrorResponse> {
    let acp = require_acp(&state)?;
    acp.cancel_auth().await;
    Ok(no_content())
}

/// `POST /api/antigravity/acp/auth/logout`
pub(super) async fn auth_logout(State(state): State<AppState>) -> Result<Response, ErrorResponse> {
    let acp = require_acp(&state)?;
    acp.logout().await.map_err(|e| map_acp_error(&e))?;
    state.publish(escape_types::EventEnvelope::now(
        "models-dev.refreshed",
        json!({}),
    ));
    Ok(no_content())
}

/// `POST /api/antigravity/acp/usage/refresh`
pub(super) async fn refresh_usage(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let report = acp
        .refresh_all_usage()
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(report))))
}

/// `GET /api/antigravity/acp/sessions`
pub(super) async fn list_sessions(
    State(state): State<AppState>,
    query: Result<Query<SessionsQuery>, QueryRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Query(query) = query.map_err(|err| ErrorResponse::from(query_error(err)))?;
    let acp = require_acp(&state)?;
    let cwd = query.cwd.map(PathBuf::from);
    let sessions = acp
        .list_sessions(cwd.as_deref())
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!({ "sessions": sessions }))))
}

/// `POST /api/antigravity/acp/sessions`
pub(super) async fn new_session(
    State(state): State<AppState>,
    body: Result<Json<NewSessionBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    let cwd = body
        .cwd
        .map_or_else(|| state.directory().to_path_buf(), PathBuf::from);
    let session = acp
        .new_session(
            &cwd,
            body.mode_id.as_deref(),
            body.system_prompt_append.as_deref(),
        )
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(session))))
}

/// `POST /api/antigravity/acp/sessions/{id}/prompt`
pub(super) async fn send_prompt(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<PromptBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    let outcome = acp
        .send_prompt(&id, &body.text, &body.attachments)
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(outcome))))
}

/// `POST /api/antigravity/acp/sessions/{id}/cancel`
pub(super) async fn cancel_prompt(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let acp = require_acp(&state)?;
    acp.cancel_prompt(&id)
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(no_content())
}

/// `POST /api/antigravity/acp/sessions/{id}/config`
pub(super) async fn set_session_config(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<ConfigBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    let session = acp
        .set_session_config(&id, &body.config_id, &body.value)
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(session))))
}

/// `POST /api/antigravity/acp/sessions/{id}/mode`
pub(super) async fn set_session_mode(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<ModeBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    let session = acp
        .set_session_mode(&id, &body.mode_id)
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(Json(DataEnvelope::new(json!(session))))
}

/// `POST /api/antigravity/acp/sessions/{id}/close`
pub(super) async fn close_session(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let acp = require_acp(&state)?;
    acp.close_session(&id)
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(no_content())
}

/// `POST /api/antigravity/acp/permissions/{id}/reply`
pub(super) async fn reply_permission(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<PermissionReplyBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    acp.reply_permission(&id, body.option_id.as_deref())
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(no_content())
}

/// `POST /api/antigravity/acp/questions/{id}/reply`
pub(super) async fn reply_question(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<QuestionReplyBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let acp = require_acp(&state)?;
    acp.reply_question(&id, body.answers)
        .await
        .map_err(|e| map_acp_error(&e))?;
    Ok(no_content())
}
