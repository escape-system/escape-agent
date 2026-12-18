//! HTTP route handlers for `/api/antigravity/acp/profiles/*` multi-profile pool management.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use escape_antigravity::acp::AntigravityAuthMethod;
use escape_types::DataEnvelope;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{map_acp_error, require_acp};
use crate::AppState;
use crate::data::schema_error;
use crate::error::ErrorResponse;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CreateProfileBody {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    auth_method: Option<AntigravityAuthMethod>,
}

/// `GET /api/antigravity/acp/profiles`
pub(super) async fn list_profiles(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let active_id = acp.active_profile_id();
    let profiles = acp.list_profiles();
    Ok(Json(DataEnvelope::new(json!({
        "activeProfileId": active_id,
        "profiles": profiles,
    }))))
}

/// `POST /api/antigravity/acp/profiles`
pub(super) async fn add_profile(
    State(state): State<AppState>,
    body: Result<Json<CreateProfileBody>, JsonRejection>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let acp = require_acp(&state)?;
    let profiles = acp
        .add_profile(&body.id, body.label.as_deref(), body.auth_method)
        .map_err(|err| map_acp_error(&err))?;
    Ok(Json(DataEnvelope::new(json!({
        "activeProfileId": acp.active_profile_id(),
        "profiles": profiles,
    }))))
}

/// `POST /api/antigravity/acp/profiles/{id}/select`
pub(super) async fn select_profile(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let profiles = acp
        .select_profile(&id)
        .await
        .map_err(|err| map_acp_error(&err))?;
    Ok(Json(DataEnvelope::new(json!({
        "activeProfileId": acp.active_profile_id(),
        "profiles": profiles,
    }))))
}

/// `DELETE /api/antigravity/acp/profiles/{id}`
pub(super) async fn remove_profile(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let profiles = acp
        .remove_profile(&id)
        .await
        .map_err(|err| map_acp_error(&err))?;
    Ok(Json(DataEnvelope::new(json!({
        "activeProfileId": acp.active_profile_id(),
        "profiles": profiles,
    }))))
}

/// `POST /api/antigravity/acp/profiles/rotate`
pub(super) async fn rotate_profile(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let acp = require_acp(&state)?;
    let rotated = acp
        .rotate_profile("manual_rotate")
        .await
        .map_err(|err| map_acp_error(&err))?;
    let active_id = acp.active_profile_id();
    let profiles = acp.list_profiles();
    let mut payload = serde_json::Map::new();
    payload.insert("activeProfileId".to_owned(), json!(active_id));
    payload.insert("profiles".to_owned(), json!(profiles));
    if let Some(next_id) = rotated {
        payload.insert("rotatedToProfile".to_owned(), json!(next_id));
    }
    Ok(Json(DataEnvelope::new(Value::Object(payload))))
}
