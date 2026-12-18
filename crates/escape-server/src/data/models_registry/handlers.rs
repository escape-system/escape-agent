// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::HeaderValue;
use axum::http::header::{CACHE_CONTROL, HeaderName};
use axum::response::{IntoResponse, Response};
use escape_types::{ApiError, DataEnvelope};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::AppState;
use crate::data::{query_error, require_catalog, schema_error};
use crate::error::ErrorResponse;

use super::assembly::build_registry;
use super::validation::{deep_merge, patch_to_config, validate_model_refs};
use super::wire::{ModelsPatch, RegistryBody};

/// `GET /api/models/registry?sessionID=`
#[derive(Debug, Deserialize)]
pub struct RegistryQuery {
    #[serde(rename = "sessionID", default)]
    session_id: Option<String>,
    /// `?usage=0` (or `false`) omits the per-model usage rollup. The Models tab
    /// paints with `usage=0` and refetches with usage when the usage section
    /// opens; absent or `1` keeps the full body (docs/15-performance.md).
    #[serde(default)]
    usage: Option<String>,
}

pub async fn registry(
    State(state): State<AppState>,
    params: Result<Query<RegistryQuery>, QueryRejection>,
) -> Result<Json<DataEnvelope<RegistryBody>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let include_usage = params
        .usage
        .as_deref()
        .is_none_or(|value| !matches!(value.trim(), "0" | "false"));
    let body = build_registry(&state, params.session_id.as_deref(), include_usage).await?;
    Ok(Json(DataEnvelope::new(body)))
}

/// `PUT /api/config/models`
pub async fn put_models(
    State(state): State<AppState>,
    body: Result<Json<ModelsPatch>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(patch) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let catalog = require_catalog(&state)?;
    validate_model_refs(&state, catalog.as_ref(), &patch)?;

    // `update_document` re-reads the file under its lock and the closure below
    // deep-merges onto that on-disk block, so two PUTs in one process cannot
    // resurrect a value the first one replaced. The merged block is handed back
    // so the config cell can be updated with exactly what was committed.
    let write_value = patch_to_config(&patch);
    let dir = crate::data::config_patch::write_dir(&state);
    let written = tokio::task::spawn_blocking(move || {
        let mut written = Value::Object(Map::new());
        crate::data::config_patch::update_document(&dir, |document| {
            let current = document
                .get("models")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            if !current.is_object() {
                return Err(ApiError::bad_request(
                    "existing config models is not an object",
                ));
            }
            let merged = deep_merge(&current, &write_value);
            document.insert("models".to_owned(), merged.clone());
            written = merged;
            Ok(())
        })?;
        Ok::<Value, ApiError>(written)
    })
    .await
    .map_err(|error| {
        ErrorResponse::from(ApiError::internal(format!(
            "config write task failed: {error}"
        )))
    })?
    .map_err(ErrorResponse::from)?;

    // Publish the committed block to the live cell. This is what makes the PUT
    // take effect for the next spawn AND for the echo below without a restart:
    // the runtime re-parses `models` per spawn from this cell, and the registry
    // reads the same cell. An external edit to the file still needs a restart
    // (nothing watches it).
    if let Some(config) = state.config() {
        config.set_models(written);
    }

    // The echo is built by the same path as a later GET, from the cell just
    // updated, so PUT→GET cannot disagree.
    // The PUT echo keeps the full body: the UI reconciles the saved policy
    // against real usage, and a save is not the first paint.
    let registry = build_registry(&state, None, true).await?;
    let mut response = Json(DataEnvelope::new(registry)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // No restart banner: the change is live. The reload hint tells a client what
    // was applied.
    response.headers_mut().insert(
        HeaderName::from_static("x-escape-config-reloaded"),
        HeaderValue::from_static("models"),
    );
    Ok(response)
}
