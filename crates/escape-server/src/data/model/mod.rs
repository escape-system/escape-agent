//! Model and provider routes.
//!
//! All four routes use the location envelope (`{location, data}`). There is no
//! fallback catalog: when none is attached the routes answer the documented
//! `503 ServiceUnavailableError` instead of inventing an empty model list.
//!
//! The catalog is immutable once attached; the `providers` configuration
//! overlay is applied when the catalog is built at startup, not per request.
//! See [`crate::catalog_from_config`].
//!
//! Only available providers are exposed: explicitly configured providers,
//! providers with a stored credential, and providers whose environment variable
//! is set. Disabled providers are never available.

mod availability;
mod discovery;
mod refresh;

use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use escape_llm::{LlmError, ModelInfo, ProviderInfo};
use escape_types::{ApiError, LocationEnvelope};
use serde_json::json;

use crate::AppState;
use crate::data::location;
use crate::data::require_catalog;
use crate::data::require_config;
use crate::error::ErrorResponse;

#[allow(unused_imports)]
pub(crate) use availability::active_provider_ids;
pub(crate) use availability::{
    ModelCache, active_provider_ids_with_credentials, available_provider_ids,
    available_provider_ids_with_credentials, filtered_catalog_models, filtered_providers_json,
    has_direct_google_access_with_credentials, load_credentials, location_envelope_response,
};
pub(crate) use discovery::spawn_provider_discovery;
pub use discovery::{
    ProviderDiscoveryReport, apply_discovery_targets, apply_discovery_targets_skipping,
    discover_provider_models,
};
pub use refresh::refresh_models;

struct Params {
    pairs: Vec<(String, String)>,
}

impl Params {
    fn parse(raw: Option<&str>) -> Self {
        let pairs = url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
        Self { pairs }
    }

    fn first(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn list(&self, key: &str) -> Vec<String> {
        self.pairs
            .iter()
            .filter(|(name, _)| name == key)
            .flat_map(|(_, value)| value.split(','))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

/// `GET /api/model?types=`
pub async fn models(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ErrorResponse> {
    let params = Params::parse(raw.as_deref());
    let catalog = require_catalog(&state)?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.first("location[directory]")).await;

    let credentials = load_credentials(&state).await;
    let available = available_provider_ids_with_credentials(&state, catalog.as_ref(), &credentials);
    let direct_google =
        has_direct_google_access_with_credentials(&state, catalog.as_ref(), &credentials);
    let types = params.list("types");
    let (models, json_array) =
        filtered_catalog_models(&state, catalog.as_ref(), &available, direct_google);

    if types.is_empty() {
        return Ok(location_envelope_response(
            &resolved.reference(),
            &json_array,
        ));
    }

    let filtered: Vec<ModelInfo> = models
        .iter()
        .filter(|model| {
            model
                .kind
                .as_deref()
                .is_some_and(|kind| types.iter().any(|wanted| wanted.eq_ignore_ascii_case(kind)))
        })
        .cloned()
        .collect();
    Ok(Json(LocationEnvelope::new(resolved.reference(), filtered)).into_response())
}

/// `GET /api/model/default`
pub async fn default_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<LocationEnvelope<ModelInfo>>, ErrorResponse> {
    let params = Params::parse(raw.as_deref());
    let catalog = require_catalog(&state)?;
    let config = require_config(&state)?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.first("location[directory]")).await;

    let Some(reference) = config.model() else {
        return Err(model_not_found("", "", "No default model configured".to_owned()).into());
    };
    let model = match catalog.resolve(&reference) {
        Ok(model) => model,
        Err(error) => {
            if let Some(ag) = state.antigravity()
                && let Some(resolved) = ag.resolve_catalog_model(catalog.as_ref(), &reference)
            {
                resolved
            } else if let Some(resolved) = state
                .external_agents()
                .all()
                .into_iter()
                .find_map(|driver| driver.resolve_catalog_model(catalog.as_ref(), &reference))
            {
                resolved
            } else if let Some(acp) = state.antigravity_acp()
                && let Some(resolved) = acp.resolve_catalog_model(catalog.as_ref(), &reference)
            {
                resolved
            } else {
                return Err(ErrorResponse::from(resolve_error(&error)));
            }
        }
    };
    let available = available_provider_ids(&state, catalog.as_ref()).await;
    if !available.contains(&model.provider.id) {
        return Err(model_not_found(
            &model.provider.id,
            &model.model.id,
            format!(
                "Default model provider is not available: {}",
                model.provider.id
            ),
        )
        .into());
    }

    Ok(Json(LocationEnvelope::new(
        resolved.reference(),
        model.model,
    )))
}

/// `GET /api/provider`
pub async fn providers(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ErrorResponse> {
    let params = Params::parse(raw.as_deref());
    let catalog = require_catalog(&state)?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.first("location[directory]")).await;
    let available = available_provider_ids(&state, catalog.as_ref()).await;
    let json_array = filtered_providers_json(&state, catalog.as_ref(), &available);
    Ok(location_envelope_response(
        &resolved.reference(),
        &json_array,
    ))
}

/// `GET /api/provider/:id`
pub async fn provider(
    Path(id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<LocationEnvelope<ProviderInfo>>, ErrorResponse> {
    let params = Params::parse(raw.as_deref());
    let catalog = require_catalog(&state)?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.first("location[directory]")).await;
    let available = available_provider_ids(&state, catalog.as_ref()).await;
    let synthesized_acp = available
        .contains(&id)
        .then(|| {
            state
                .external_agents()
                .get(&id)
                .map(|driver| driver.provider_info())
                .or_else(|| {
                    (id == escape_antigravity::acp::ACP_PROVIDER_ID)
                        .then(|| state.antigravity_acp().map(|acp| acp.acp_provider_info()))
                        .flatten()
                })
        })
        .flatten();
    let provider = catalog
        .provider(&id)
        .filter(|_| available.contains(&id))
        .cloned()
        .or(synthesized_acp);
    let Some(provider) = provider else {
        return Err(ApiError::not_found(
            "ProviderNotFoundError",
            format!("Provider not found: {id}"),
        )
        .with("providerID", json!(id))
        .into());
    };
    Ok(Json(LocationEnvelope::new(resolved.reference(), provider)))
}

fn model_not_found(provider: &str, model: &str, message: String) -> ApiError {
    ApiError::not_found("ModelNotFoundError", message)
        .with("providerID", json!(provider))
        .with("modelID", json!(model))
}

fn resolve_error(error: &LlmError) -> ApiError {
    match error {
        LlmError::UnknownModel {
            provider, model, ..
        }
        | LlmError::UnknownVariant {
            provider, model, ..
        }
        | LlmError::UnsupportedProtocol {
            provider, model, ..
        } => model_not_found(provider, model, error.to_string()),
        LlmError::UnknownProvider { provider, .. } => {
            model_not_found(provider, "", error.to_string())
        }
        _ => model_not_found("", "", error.to_string()),
    }
}
