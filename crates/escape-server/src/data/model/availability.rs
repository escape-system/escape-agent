use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use escape_antigravity::ANTIGRAVITY_PROVIDER_ID;
use escape_antigravity::acp::ACP_PROVIDER_ID;
use escape_llm::{Activation, Catalog, ModelInfo, ProviderInfo};
use escape_types::LocationRef;
use serde_json::Value;

use crate::AppState;

#[derive(Debug, Clone)]
struct EnvProviderEntry {
    id: String,
    activation: Activation,
    env: Vec<String>,
}

#[derive(Debug, Clone)]
struct CachedModelsData {
    catalog_ptr: usize,
    available: BTreeSet<String>,
    direct_google: bool,
    ag_models: Vec<ModelInfo>,
    acp_models: Vec<ModelInfo>,
    models: Arc<Vec<ModelInfo>>,
    json_array: Arc<Bytes>,
}

#[derive(Debug, Clone)]
struct CachedProvidersData {
    catalog_ptr: usize,
    available: BTreeSet<String>,
    acp_provider: Option<ProviderInfo>,
    json_array: Arc<Bytes>,
}

/// Per-`AppState` cache for extracted catalog provider metadata and pre-filtered
/// `/api/model` and `/api/provider` JSON payloads, plus per-provider discovery
/// debounce state.
#[derive(Debug, Default)]
pub(crate) struct ModelCache {
    env_providers: Mutex<Option<(usize, Vec<EnvProviderEntry>)>>,
    models_data: Mutex<Option<CachedModelsData>>,
    providers_data: Mutex<Option<CachedProvidersData>>,
    discovery_state: Mutex<DiscoveryDebounceState>,
}

#[derive(Debug, Default)]
struct DiscoveryDebounceState {
    in_flight: HashSet<String>,
    last_started: HashMap<String, Instant>,
}

impl ModelCache {
    pub(super) fn try_begin_provider_discovery(
        &self,
        provider_id: &str,
        debounce: Duration,
    ) -> bool {
        let now = Instant::now();
        let mut guard = self
            .discovery_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.in_flight.contains(provider_id) {
            return false;
        }
        if let Some(last) = guard.last_started.get(provider_id)
            && now.duration_since(*last) < debounce
        {
            return false;
        }
        guard.in_flight.insert(provider_id.to_owned());
        guard.last_started.insert(provider_id.to_owned(), now);
        true
    }

    pub(super) fn finish_provider_discovery(&self, provider_id: &str) {
        let mut guard = self
            .discovery_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.in_flight.remove(provider_id);
    }

    fn provider_env_list(&self, catalog: &Catalog) -> Vec<EnvProviderEntry> {
        let ptr = std::ptr::from_ref(catalog) as usize;
        {
            let guard = self
                .env_providers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((cached_ptr, entries)) = &*guard
                && *cached_ptr == ptr
            {
                return entries.clone();
            }
        }
        let entries: Vec<EnvProviderEntry> = catalog
            .providers_iter()
            .map(|provider| EnvProviderEntry {
                id: provider.id.clone(),
                activation: provider.activation,
                env: provider.env.clone(),
            })
            .collect();
        let mut guard = self
            .env_providers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some((ptr, entries.clone()));
        entries
    }
}

pub(crate) async fn load_credentials(state: &AppState) -> Vec<Value> {
    let Some(store) = state.store() else {
        return Vec::new();
    };
    match store.list_credentials().await {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(%error, "could not list credentials for provider availability");
            Vec::new()
        }
    }
}

/// Providers the client may actually use: configured in the `providers` map,
/// backed by a stored credential, or reachable through one of their environment
/// variables. Disabled providers are never available.
pub(crate) async fn available_provider_ids(
    state: &AppState,
    catalog: &Catalog,
) -> BTreeSet<String> {
    let credentials = load_credentials(state).await;
    available_provider_ids_with_credentials(state, catalog, &credentials)
}

pub(super) fn has_non_empty_env(
    names: &[String],
    lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> bool {
    names
        .iter()
        .any(|name| lookup(name).is_some_and(|value| !value.is_empty()))
}

fn add_subscription_alias(catalog: &Catalog, available: &mut BTreeSet<String>, id: &str) {
    let alias = match id {
        "opencode-go" => "opencode",
        "opencode" => "opencode-go",
        _ => return,
    };
    if catalog
        .provider(alias)
        .is_some_and(|provider| provider.activation != Activation::Disabled)
    {
        available.insert(alias.to_owned());
    }
}

fn insert_enabled(catalog: &Catalog, set: &mut BTreeSet<String>, id: &str) {
    if catalog
        .provider(id)
        .is_some_and(|provider| provider.activation != Activation::Disabled)
    {
        set.insert(id.to_owned());
    }
}

fn insert_acp_if_signed_in(state: &AppState, catalog: &Catalog, set: &mut BTreeSet<String>) {
    for driver in state.external_agents().all() {
        let provider_id = driver.provider_id();
        if driver.has_signed_in_profile()
            && catalog
                .provider(provider_id)
                .is_none_or(|provider| provider.activation != Activation::Disabled)
        {
            set.insert(provider_id.to_owned());
        }
    }
    if let Some(acp) = state.antigravity_acp()
        && acp.has_signed_in_profile()
        && catalog
            .provider(ACP_PROVIDER_ID)
            .is_none_or(|provider| provider.activation != Activation::Disabled)
    {
        set.insert(ACP_PROVIDER_ID.to_owned());
    }
}

fn upsert_provider_models(models: &mut Vec<ModelInfo>, provider_id: &str, extras: &[ModelInfo]) {
    for extra in extras {
        if let Some(pos) = models
            .iter()
            .position(|m| m.provider_id == provider_id && m.id == extra.id)
        {
            models[pos] = extra.clone();
        } else {
            models.push(extra.clone());
        }
    }
}

pub(crate) fn available_provider_ids_with_credentials(
    state: &AppState,
    catalog: &Catalog,
    credentials: &[Value],
) -> BTreeSet<String> {
    let mut available = BTreeSet::new();

    if let Some(config) = state.config()
        && let Some(providers) = config
            .merged_arc()
            .get("providers")
            .and_then(Value::as_object)
    {
        for id in providers.keys() {
            insert_enabled(catalog, &mut available, id);
        }
    }

    let antigravity_attached = state.antigravity().is_some();
    for entry in credentials {
        let Some(id) = entry.get("integrationID").and_then(Value::as_str) else {
            continue;
        };
        let is_oauth = entry.pointer("/value/type").and_then(Value::as_str) == Some("oauth");
        if id == ANTIGRAVITY_PROVIDER_ID && is_oauth && !antigravity_attached {
            continue;
        }
        insert_enabled(catalog, &mut available, id);
        add_subscription_alias(catalog, &mut available, id);
    }

    for provider in state.model_cache().provider_env_list(catalog) {
        if provider.activation == Activation::Disabled {
            continue;
        }
        if has_non_empty_env(&provider.env, |name| std::env::var_os(name)) {
            available.insert(provider.id);
        }
    }

    if let Some(ag) = state.antigravity()
        && ag.account_count() > 0
    {
        insert_enabled(catalog, &mut available, "google");
    }

    insert_acp_if_signed_in(state, catalog, &mut available);

    available
}

#[allow(dead_code)]
pub(crate) async fn active_provider_ids(state: &AppState, catalog: &Catalog) -> BTreeSet<String> {
    let credentials = load_credentials(state).await;
    active_provider_ids_with_credentials(state, catalog, &credentials)
}

pub(crate) fn active_provider_ids_with_credentials(
    state: &AppState,
    catalog: &Catalog,
    credentials: &[Value],
) -> BTreeSet<String> {
    let mut active = BTreeSet::new();
    let antigravity_attached = state.antigravity().is_some();

    let mut credential_integrations: BTreeSet<String> = BTreeSet::new();
    let mut active_integrations: BTreeSet<String> = BTreeSet::new();
    let mut google_direct_key = false;
    for entry in credentials {
        let Some(id) = entry.get("integrationID").and_then(Value::as_str) else {
            continue;
        };
        credential_integrations.insert(id.to_owned());
        if entry.get("active").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        active_integrations.insert(id.to_owned());
        let is_oauth = entry.pointer("/value/type").and_then(Value::as_str) == Some("oauth");
        if id == ANTIGRAVITY_PROVIDER_ID {
            if antigravity_attached {
                if !is_oauth {
                    google_direct_key = true;
                }
                continue;
            }
            if is_oauth {
                continue;
            }
        }
        insert_enabled(catalog, &mut active, id);
    }

    for id in &active_integrations {
        for partner in escape_llm::registry::builtin_registry().subscription_partners(id) {
            insert_enabled(catalog, &mut active, partner);
        }
    }
    if google_direct_key {
        insert_enabled(catalog, &mut active, ANTIGRAVITY_PROVIDER_ID);
    }

    if let Some(config) = state.config()
        && let Some(providers) = config
            .merged_arc()
            .get("providers")
            .and_then(Value::as_object)
    {
        for id in providers.keys() {
            if credential_integrations.contains(id) {
                continue;
            }
            insert_enabled(catalog, &mut active, id);
        }
    }

    for provider in state.model_cache().provider_env_list(catalog) {
        if provider.activation == Activation::Disabled {
            continue;
        }
        if credential_integrations.contains(&provider.id) {
            continue;
        }
        if has_non_empty_env(&provider.env, |name| std::env::var_os(name)) {
            active.insert(provider.id);
        }
    }

    if antigravity_attached
        && let Some(ag) = state.antigravity()
        && ag.has_usable_accounts()
    {
        insert_enabled(catalog, &mut active, ANTIGRAVITY_PROVIDER_ID);
    }

    insert_acp_if_signed_in(state, catalog, &mut active);

    active
}

pub(crate) fn has_direct_google_access_with_credentials(
    state: &AppState,
    catalog: &Catalog,
    credentials: &[Value],
) -> bool {
    let antigravity_attached = state.antigravity().is_some();
    if let Some(config) = state.config()
        && config
            .merged_arc()
            .get("providers")
            .and_then(Value::as_object)
            .is_some_and(|p| p.contains_key(ANTIGRAVITY_PROVIDER_ID))
    {
        return true;
    }
    if credentials.iter().any(|entry| {
        entry.get("integrationID").and_then(Value::as_str) == Some(ANTIGRAVITY_PROVIDER_ID)
            && entry.get("active").and_then(Value::as_bool) == Some(true)
            && entry.pointer("/value/type").and_then(Value::as_str) != Some("oauth")
    }) {
        return true;
    }
    if catalog
        .provider(ANTIGRAVITY_PROVIDER_ID)
        .is_some_and(|provider| has_non_empty_env(&provider.env, |name| std::env::var_os(name)))
    {
        return true;
    }
    !antigravity_attached
        && !credentials.iter().any(|entry| {
            entry.get("integrationID").and_then(Value::as_str) == Some(ANTIGRAVITY_PROVIDER_ID)
                && entry.pointer("/value/type").and_then(Value::as_str) == Some("oauth")
        })
}

pub(crate) fn filtered_catalog_models(
    state: &AppState,
    catalog: &Catalog,
    available: &BTreeSet<String>,
    direct_google: bool,
) -> (Arc<Vec<ModelInfo>>, Arc<Bytes>) {
    let catalog_ptr = std::ptr::from_ref(catalog) as usize;
    let ag_models = if available.contains("google")
        && let Some(ag) = state.antigravity()
    {
        ag.antigravity_model_infos()
    } else {
        Vec::new()
    };

    let acp_models = if available.contains(ACP_PROVIDER_ID)
        && let Some(acp) = state.antigravity_acp()
    {
        acp.acp_model_infos()
    } else {
        Vec::new()
    };

    {
        let guard = state
            .model_cache()
            .models_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = &*guard
            && cached.catalog_ptr == catalog_ptr
            && cached.direct_google == direct_google
            && &cached.available == available
            && cached.ag_models == ag_models
            && cached.acp_models == acp_models
        {
            return (Arc::clone(&cached.models), Arc::clone(&cached.json_array));
        }
    }

    let mut models = catalog.models();
    models.retain(|model| available.contains(&model.provider_id));
    if available.contains("google") && state.antigravity().is_some() {
        if !direct_google {
            models.retain(|m| m.provider_id != "google");
        }
        upsert_provider_models(&mut models, "google", &ag_models);
    }
    if available.contains(ACP_PROVIDER_ID) && !acp_models.is_empty() {
        upsert_provider_models(&mut models, ACP_PROVIDER_ID, &acp_models);
    }
    let json_bytes = Bytes::from(serde_json::to_vec(&models).unwrap_or_else(|_| b"[]".to_vec()));
    let models = Arc::new(models);
    let json_array = Arc::new(json_bytes);
    let mut guard = state
        .model_cache()
        .models_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(CachedModelsData {
        catalog_ptr,
        available: available.clone(),
        direct_google,
        ag_models,
        acp_models,
        models: Arc::clone(&models),
        json_array: Arc::clone(&json_array),
    });
    (models, json_array)
}

pub(crate) fn filtered_providers_json(
    state: &AppState,
    catalog: &Catalog,
    available: &BTreeSet<String>,
) -> Arc<Bytes> {
    let catalog_ptr = std::ptr::from_ref(catalog) as usize;
    let acp_provider = if available.contains(ACP_PROVIDER_ID)
        && let Some(acp) = state.antigravity_acp()
    {
        Some(acp.acp_provider_info())
    } else {
        None
    };
    {
        let guard = state
            .model_cache()
            .providers_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = &*guard
            && cached.catalog_ptr == catalog_ptr
            && &cached.available == available
            && cached.acp_provider == acp_provider
        {
            return Arc::clone(&cached.json_array);
        }
    }
    let mut providers = catalog.providers();
    providers.retain(|provider| available.contains(&provider.id));
    if let Some(provider) = acp_provider.clone()
        && !providers
            .iter()
            .any(|existing| existing.id == ACP_PROVIDER_ID)
    {
        providers.push(provider);
    }
    let json_array = Arc::new(Bytes::from(
        serde_json::to_vec(&providers).unwrap_or_else(|_| b"[]".to_vec()),
    ));
    let mut guard = state
        .model_cache()
        .providers_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(CachedProvidersData {
        catalog_ptr,
        available: available.clone(),
        acp_provider,
        json_array: Arc::clone(&json_array),
    });
    json_array
}

pub(crate) fn location_envelope_response(location: &LocationRef, data_json: &[u8]) -> Response {
    let loc_bytes = serde_json::to_vec(location).unwrap_or_else(|_| b"{}".to_vec());
    let mut out = Vec::with_capacity(24 + loc_bytes.len() + data_json.len());
    out.extend_from_slice(br#"{"location":"#);
    out.extend_from_slice(&loc_bytes);
    out.extend_from_slice(br#","data":"#);
    out.extend_from_slice(data_json);
    out.push(b'}');
    let mut response = (StatusCode::OK, Body::from(out)).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::has_non_empty_env;

    #[test]
    fn empty_env_var_does_not_mark_provider_available() {
        let envs = vec!["EMPTY_KEY".to_owned(), "MISSING_KEY".to_owned()];
        assert!(!has_non_empty_env(&envs, |name| match name {
            "EMPTY_KEY" => Some(OsString::from("")),
            _ => None,
        }));
        assert!(has_non_empty_env(&envs, |name| match name {
            "MISSING_KEY" => Some(OsString::from("sk-live")),
            _ => None,
        }));
    }
}
