use std::sync::Arc;

use reqwest::Client;
use serde_json::Value;

use super::super::snapshot::{SnapshotIntern, assemble_provider_models};
use super::super::source::SourceModel;
use super::super::{Catalog, ModelInfo, ModelStatus, Protocol};
use super::frontier::{
    default_google_frontier_models, default_nous_models, default_nous_provider,
    default_vertex_frontier_models,
};
use super::{
    MIN_PLAUSIBLE_PROVIDER_MODELS, OPENCODE_GO_FEED_BRIDGE_IDS, OPENCODE_GO_INFERENCE_BASE_URL,
    OPENCODE_GO_PROVIDER_ID, OPENCODE_INFERENCE_BASE_URL, OPENCODE_PROVIDER_ID, fetch_live,
    opencode_go_models_url,
};
use crate::error::LlmError;

/// Parse an OpenAI-style `{object:"list", data:[{id, name, ...}]}` body into
/// catalog models for one provider.
pub fn parse_provider_models(body: &str, provider_id: &str) -> Result<Vec<ModelInfo>, LlmError> {
    #[derive(serde::Deserialize)]
    struct ProviderModelList {
        data: Option<Vec<SourceModel>>,
    }

    let parsed: ProviderModelList =
        serde_json::from_str(body).map_err(|error| LlmError::Catalog {
            message: format!("provider model list is not JSON: {error}"),
        })?;
    let Some(rows) = parsed.data else {
        return Err(LlmError::Catalog {
            message: "provider model list has no `data` array".to_owned(),
        });
    };
    if rows.len() < MIN_PLAUSIBLE_PROVIDER_MODELS {
        return Err(LlmError::Catalog {
            message: format!(
                "provider model list has {} models (< {MIN_PLAUSIBLE_PROVIDER_MODELS})",
                rows.len()
            ),
        });
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut entries: Vec<(String, SourceModel)> = Vec::with_capacity(rows.len());
    for row in rows {
        if row.id.is_empty() || !seen.insert(row.id.clone()) {
            continue;
        }
        let id = row.id.clone();
        entries.push((id, row));
    }
    if entries.is_empty() {
        return Err(LlmError::Catalog {
            message: "provider model list contained no usable ids".to_owned(),
        });
    }

    let mut intern = SnapshotIntern::default();
    let Some((_, mut models)) = assemble_provider_models(
        provider_id,
        provider_id.to_owned(),
        Vec::new(),
        entries,
        &mut intern,
    ) else {
        return Err(LlmError::Catalog {
            message: "provider model list produced no catalog models".to_owned(),
        });
    };
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

/// Whether a fetched provider model list may take over membership.
#[must_use]
pub fn is_plausible_provider_list(fetched: usize, served: usize) -> bool {
    fetched >= MIN_PLAUSIBLE_PROVIDER_MODELS && fetched.saturating_mul(2) >= served
}

/// Ids a provider model list claims, as the membership set for
/// [`Catalog::retain_provider_models`].
#[must_use]
pub fn provider_membership(models: &[ModelInfo]) -> std::collections::HashSet<String> {
    models
        .iter()
        .map(|model| model.id.as_str().to_owned())
        .collect()
}

/// Fetch the live `opencode-go` model list and parse it into catalog models.
pub async fn fetch_opencode_go_models(
    client: &Client,
    url: &str,
) -> Result<Vec<ModelInfo>, LlmError> {
    fetch_opencode_go_models_with_body(client, url)
        .await
        .map(|(_, models)| models)
}

/// Fetch the `opencode-go` model list and keep the raw body for caching.
pub async fn fetch_opencode_go_models_with_body(
    client: &Client,
    url: &str,
) -> Result<(String, Vec<ModelInfo>), LlmError> {
    let body = fetch_live(client, url).await?;
    let models = parse_provider_models(&body, OPENCODE_GO_PROVIDER_ID)?;
    Ok((body, models))
}

/// [`fetch_opencode_go_models`] against the configured live endpoint.
pub async fn fetch_opencode_go_models_now(client: &Client) -> Result<Vec<ModelInfo>, LlmError> {
    fetch_opencode_go_models(client, &opencode_go_models_url()).await
}

/// Apply a fetched provider model list to `catalog`: upsert what the feed
/// published, then withdraw what it stopped listing.
pub fn apply_provider_models(
    catalog: &mut Catalog,
    provider_id: &str,
    models: Vec<ModelInfo>,
) -> (usize, usize) {
    let served = catalog
        .models()
        .iter()
        .filter(|model| model.provider_id == provider_id)
        .count();
    let upserted = models.len();
    let mut membership = provider_membership(&models);

    let plausible = is_plausible_provider_list(upserted, served);
    let bridged: Vec<ModelInfo> = if plausible && provider_id == OPENCODE_GO_PROVIDER_ID {
        let mut rows = bridge_opencode_feed_rows_into_go_membership(catalog);
        for model in &rows {
            membership.insert(model.id.as_str().to_owned());
        }
        rows.drain(..)
            .map(|mut model| {
                model.provider_id = crate::catalog::SharedStr::intern(provider_id);
                model
            })
            .collect()
    } else {
        Vec::new()
    };

    catalog.upsert_provider_models(models);
    if !bridged.is_empty() {
        catalog.upsert_provider_models(bridged);
    }

    if !plausible {
        tracing::warn!(
            provider = provider_id,
            fetched = upserted,
            served,
            "provider model list looks truncated; keeping existing membership"
        );
        return (upserted, 0);
    }
    let removed = catalog.retain_provider_models(provider_id, &membership);
    (upserted, removed)
}

fn bridge_opencode_feed_rows_into_go_membership(catalog: &Catalog) -> Vec<ModelInfo> {
    let mut mirrors = Vec::new();
    for bridge_id in OPENCODE_GO_FEED_BRIDGE_IDS {
        let Some(feed_row) = catalog.model(OPENCODE_PROVIDER_ID, bridge_id) else {
            continue;
        };
        if feed_row.status != ModelStatus::Active
            || feed_row.kind.as_deref() != Some("chat")
            || !feed_row.capabilities.tools
            || feed_row.protocol == Protocol::Unsupported
        {
            continue;
        }
        let Ok(resolved) = catalog.resolve(&format!("{OPENCODE_PROVIDER_ID}/{bridge_id}")) else {
            continue;
        };
        let base_url = resolved.base_url.as_str();
        if base_url != OPENCODE_INFERENCE_BASE_URL && base_url != OPENCODE_GO_INFERENCE_BASE_URL {
            continue;
        }
        if catalog.model(OPENCODE_GO_PROVIDER_ID, bridge_id).is_some() {
            continue;
        }
        let mut mirror = feed_row.clone();
        mirror.provider_id = crate::catalog::SharedStr::intern(OPENCODE_GO_PROVIDER_ID);
        let settings = mirror.settings.get_or_insert_with(Default::default);
        Arc::make_mut(settings).insert(
            "baseURL".to_owned(),
            Value::String(OPENCODE_GO_INFERENCE_BASE_URL.to_owned()),
        );
        mirrors.push(mirror);
    }
    mirrors
}

/// Overlay built-in runtime providers (Nous Research plus frontier ToS-safe
/// `google` Paid Tier and `google-vertex` models) onto `catalog` before user
/// configuration overlays run, keeping cold-start and offline tests complete.
pub fn apply_builtin_providers(catalog: &mut Catalog) {
    catalog.upsert_provider(default_nous_provider());
    catalog.upsert_provider_models(default_nous_models());
    catalog.upsert_provider_models(default_google_frontier_models());
    catalog.upsert_provider_models(default_vertex_frontier_models());
}
