use std::collections::BTreeSet;
use std::sync::Mutex;

use axum::Json;
use axum::extract::State;
use escape_antigravity::ANTIGRAVITY_PROVIDER_ID;
use escape_antigravity::acp::ACP_PROVIDER_ID;
use escape_llm::catalog::refresh;
use escape_llm::{Catalog, ModelInfo};
use escape_types::{ApiError, DataEnvelope, EventEnvelope, EventLocation};
use serde_json::{Value, json};

use crate::AppState;
use crate::error::ErrorResponse;

use super::availability::load_credentials;
use super::discovery::apply_discovery_targets_skipping;

#[allow(clippy::too_many_lines)]
async fn prepare_refreshed_catalog(
    state: &AppState,
    mut catalog: Catalog,
    opencode_go: Option<&[ModelInfo]>,
    nous_models: Option<&[ModelInfo]>,
) -> Result<Catalog, String> {
    if let Some(models) = opencode_go {
        let (upserted, removed) = refresh::apply_provider_models(
            &mut catalog,
            refresh::OPENCODE_GO_PROVIDER_ID,
            models.to_vec(),
        );
        tracing::debug!(upserted, removed, "opencode-go membership applied");
    } else if let Some(Ok(cached_body)) = refresh::read_cache(&refresh::opencode_go_cache_path())
        && let Ok(cached_models) =
            refresh::parse_provider_models(&cached_body, refresh::OPENCODE_GO_PROVIDER_ID)
    {
        refresh::apply_provider_models(
            &mut catalog,
            refresh::OPENCODE_GO_PROVIDER_ID,
            cached_models,
        );
    }
    if let Some(models) = nous_models {
        catalog.upsert_provider(refresh::default_nous_provider());
        catalog.upsert_provider_models(models.to_vec());
    } else if let Some(Ok(cached_body)) = refresh::read_cache(&refresh::nous_cache_path())
        && let Ok(cached_models) = refresh::parse_nous_models(&cached_body)
    {
        catalog.upsert_provider(refresh::default_nous_provider());
        catalog.upsert_provider_models(cached_models);
    }
    let credentials = load_credentials(state).await;
    let mut skip = BTreeSet::new();
    if state.antigravity().is_some() {
        skip.insert(ANTIGRAVITY_PROVIDER_ID.to_owned());
    }
    if state.antigravity_acp().is_some() {
        skip.insert(ACP_PROVIDER_ID.to_owned());
    }
    for driver in state.external_agents().all() {
        skip.insert(driver.provider_id().to_owned());
    }
    let _ = apply_discovery_targets_skipping(
        &mut catalog,
        &credentials,
        state.config().map(std::convert::AsRef::as_ref),
        true,
        &skip,
    )
    .await;
    let reports = apply_discovery_targets_skipping(
        &mut catalog,
        &credentials,
        state.config().map(std::convert::AsRef::as_ref),
        false,
        &skip,
    )
    .await;
    let discovered: usize = reports.iter().map(|report| report.added).sum();
    if discovered > 0 {
        tracing::info!(discovered, "provider model discovery added models");
    }
    apply_catalog_overlays(state, &mut catalog)?;
    Ok(catalog)
}

pub(crate) fn apply_catalog_overlays(
    state: &AppState,
    catalog: &mut Catalog,
) -> Result<(), String> {
    if let Some(config) = state.config()
        && let Some(providers) = config.merged_arc().get("providers")
    {
        catalog.apply_config(providers).map_err(|e| e.to_string())?;
    }
    if let Some(antigravity) = state.antigravity() {
        antigravity.overlay_catalog(catalog);
    }
    if let Some(antigravity_acp) = state.antigravity_acp() {
        antigravity_acp.overlay_catalog(catalog);
    }
    for driver in state.external_agents().all() {
        let models = driver.models();
        if !models.is_empty() {
            catalog.upsert_provider(driver.provider_info());
            catalog.upsert_provider_models(models);
        }
    }
    Ok(())
}

pub(crate) fn publish_catalog(
    state: &AppState,
    cell: &escape_llm::CatalogCell,
    catalog: Catalog,
) -> usize {
    let count = catalog.model_count();
    let previous = cell.swap(catalog);
    drop(previous);
    escape_llm::catalog::gc_interned_strings();
    let mut envelope = EventEnvelope::now("models-dev.refreshed", json!({}));
    envelope.location = Some(EventLocation {
        directory: state.directory().to_string_lossy().into_owned(),
    });
    state.publish(envelope);
    count
}

async fn finalize_refreshed_catalog(
    state: &AppState,
    cell: &escape_llm::CatalogCell,
    catalog: Catalog,
    opencode_go: Option<&[ModelInfo]>,
    nous_models: Option<&[ModelInfo]>,
) -> Result<usize, String> {
    let prepared = prepare_refreshed_catalog(state, catalog, opencode_go, nous_models).await?;
    Ok(publish_catalog(state, cell, prepared))
}

/// `POST /api/model/refresh`
pub async fn refresh_models(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<Value>>, ErrorResponse> {
    let Some(cell) = state.catalog_cell().cloned() else {
        return Err(ApiError::service_unavailable("model catalog not loaded").into());
    };
    let url = refresh::models_url();
    let cache = refresh::cache_path();
    let client = refresh::client();
    let go_url = refresh::opencode_go_models_url();
    let (opencode_go_result, nous_result) = tokio::join!(
        refresh::fetch_opencode_go_models_with_body(&client, &go_url),
        refresh::fetch_nous_models_now(&client),
    );
    let opencode_go = match opencode_go_result {
        Ok((raw, models)) => {
            if let Err(error) = refresh::write_cache(&refresh::opencode_go_cache_path(), &raw) {
                tracing::debug!(%error, "opencode-go model list cache write skipped");
            }
            Some(models)
        }
        Err(error) => {
            tracing::debug!(%error, "live opencode-go model list refresh skipped");
            None
        }
    };
    let nous_models = match nous_result {
        Ok((raw, models)) => {
            if let Err(error) = refresh::write_cache(&refresh::nous_cache_path(), &raw) {
                tracing::debug!(%error, "nous model list cache write skipped");
            }
            Some(models)
        }
        Err(error) => {
            tracing::debug!(%error, "live nous model list refresh skipped");
            None
        }
    };
    let staged: Mutex<Option<Catalog>> = Mutex::new(None);
    let apply = |body: &str| -> Result<(), String> {
        let mut live = refresh::parse_live(body).map_err(|e| e.to_string())?;
        if !refresh::is_plausible(&live) {
            return Err(format!(
                "published catalog has only {} models",
                live.models().len()
            ));
        }
        refresh::apply_builtin_providers(&mut live);
        *staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(live);
        Ok(())
    };
    let fetched = refresh::refresh_now(&client, &url, &cache, apply).await;
    let staged = staged
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let catalog = match fetched {
        Ok(()) => staged.unwrap_or_else(|| cell.current().as_ref().clone()),
        Err(error) => {
            if opencode_go.is_none() && nous_models.is_none() {
                return Err(ApiError::new(502, "ProviderError", error).into());
            }
            tracing::debug!(%error, "model feed refresh failed; applying the cached feeds");
            cell.current().as_ref().clone()
        }
    };
    let total = finalize_refreshed_catalog(
        &state,
        &cell,
        catalog,
        opencode_go.as_deref(),
        nous_models.as_deref(),
    )
    .await
    .map_err(|e| ApiError::new(502, "ProviderError", e))?;
    Ok(Json(DataEnvelope::new(json!({
        "modelCount": total,
        "refreshed": true,
    }))))
}
