use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use escape_antigravity::ANTIGRAVITY_PROVIDER_ID;
use escape_antigravity::acp::ACP_PROVIDER_ID;
use escape_llm::catalog::refresh;
use escape_llm::{Activation, Catalog, ProviderInfo};
use futures_util::stream::{self, StreamExt};
use serde_json::{Map, Value};

use crate::AppState;
use crate::data::quotas::{
    resolve_custom_provider_base_url, resolve_provider_api_key, resolve_provider_base_url,
};

use super::availability::{has_non_empty_env, load_credentials};

const SPECIALIZED_DISCOVERY_PROVIDERS: [&str; 3] = [
    "opencode",
    refresh::OPENCODE_GO_PROVIDER_ID,
    refresh::NOUS_PROVIDER_ID,
];
const MAX_DISCOVERY_CONCURRENCY: usize = 8;
const PROVIDER_DISCOVERY_DEBOUNCE: Duration = Duration::from_secs(2);
const PROVIDER_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);

fn skipped_providers(state: &AppState) -> BTreeSet<String> {
    let mut skip = BTreeSet::new();
    if state.antigravity().is_some() {
        skip.insert(ANTIGRAVITY_PROVIDER_ID.to_owned());
    }
    if state.antigravity_acp().is_some() {
        skip.insert(ACP_PROVIDER_ID.to_owned());
    }
    skip
}

struct ProviderDiscoveryGuard {
    state: AppState,
    provider_id: String,
}

impl Drop for ProviderDiscoveryGuard {
    fn drop(&mut self) {
        self.state
            .model_cache()
            .finish_provider_discovery(&self.provider_id);
    }
}

/// Spawn a detached, debounced, timeout-bounded background discovery refresh
/// for a single provider after connecting or activating a credential.
///
/// Never blocks the caller and never logs key material.
pub(crate) fn spawn_provider_discovery(state: &AppState, provider_id: &str) {
    let Some(cell) = state.catalog_cell().cloned() else {
        return;
    };
    let skip = skipped_providers(state);
    if skip.contains(provider_id)
        || SPECIALIZED_DISCOVERY_PROVIDERS.contains(&provider_id)
        || provider_id == "google-vertex"
    {
        return;
    }
    if !state
        .model_cache()
        .try_begin_provider_discovery(provider_id, PROVIDER_DISCOVERY_DEBOUNCE)
    {
        return;
    }
    let state = state.clone();
    let provider_id = provider_id.to_owned();
    tokio::spawn(async move {
        let _guard = ProviderDiscoveryGuard {
            state: state.clone(),
            provider_id: provider_id.clone(),
        };
        let credentials = load_credentials(&state).await;
        let base_catalog = cell.current();
        let Some(target) = single_discovery_target(
            base_catalog.as_ref(),
            &provider_id,
            &credentials,
            state.config().map(std::convert::AsRef::as_ref),
            &skip,
        ) else {
            return;
        };
        let client = refresh::client();
        let Ok(res) = tokio::time::timeout(
            PROVIDER_DISCOVERY_TIMEOUT,
            escape_llm::catalog::discovery::fetch_discovery(&client, &target),
        )
        .await
        else {
            tracing::debug!(
                provider = %provider_id,
                timeout_secs = PROVIDER_DISCOVERY_TIMEOUT.as_secs(),
                "background provider model discovery timed out"
            );
            return;
        };
        let discovered = match res {
            Ok(discovered) => discovered,
            Err(error) => {
                tracing::debug!(
                    provider = %provider_id,
                    %error,
                    "background provider model discovery failed"
                );
                return;
            }
        };
        let path = escape_llm::catalog::discovery::discovery_cache_path_for(
            &target.provider_id,
            &target.base_url,
        );
        if let Err(error) = refresh::write_cache_async(&path, &discovered.raw_body).await {
            tracing::debug!(
                %error,
                provider = %provider_id,
                "provider model discovery cache write skipped"
            );
        }
        let mut updated = cell.current().as_ref().clone();
        let applied = escape_llm::catalog::discovery::apply_discovered_models(
            &mut updated,
            &provider_id,
            discovered.models,
        );
        if applied.added == 0 {
            return;
        }
        if let Err(error) = super::refresh::apply_catalog_overlays(&state, &mut updated) {
            tracing::warn!(
                provider = %provider_id,
                %error,
                "skipped catalog swap after background discovery overlay failed"
            );
            return;
        }
        super::refresh::publish_catalog(&state, &cell, updated);
        tracing::info!(
            provider = %provider_id,
            added = applied.added,
            "background provider model discovery added models"
        );
    });
}

/// Outcome of one provider's discovery poll.
#[derive(Debug, Clone)]
pub struct ProviderDiscoveryReport {
    /// Catalog provider the poll targeted.
    pub provider_id: String,
    /// Ids the catalog did not serve and now does.
    pub added: usize,
    /// Ids the catalog already served; left untouched.
    pub skipped_existing: usize,
    /// Why the poll produced nothing. When set, the catalog is unchanged.
    pub error: Option<String>,
}

/// Discover models for every reachable provider, keyed off the caller's state.
pub async fn discover_provider_models(
    state: &AppState,
    catalog: &mut Catalog,
    use_cache_only: bool,
) -> Vec<ProviderDiscoveryReport> {
    let credentials = load_credentials(state).await;
    let skip = skipped_providers(state);
    apply_discovery_targets_skipping(
        catalog,
        &credentials,
        state.config().map(std::convert::AsRef::as_ref),
        use_cache_only,
        &skip,
    )
    .await
}

/// Discover models without an [`AppState`] (the CLI boot path uses this).
pub async fn apply_discovery_targets(
    catalog: &mut Catalog,
    credentials: &[Value],
    config: Option<&escape_config::ConfigService>,
    use_cache_only: bool,
) -> Vec<ProviderDiscoveryReport> {
    apply_discovery_targets_skipping(
        catalog,
        credentials,
        config,
        use_cache_only,
        &BTreeSet::new(),
    )
    .await
}

/// [`apply_discovery_targets`] with providers that must not be targeted.
pub async fn apply_discovery_targets_skipping(
    catalog: &mut Catalog,
    credentials: &[Value],
    config: Option<&escape_config::ConfigService>,
    use_cache_only: bool,
    skip: &BTreeSet<String>,
) -> Vec<ProviderDiscoveryReport> {
    let targets = discovery_targets(catalog, credentials, config, skip);
    if targets.is_empty() {
        return Vec::new();
    }
    if use_cache_only {
        return targets
            .iter()
            .filter_map(|target| apply_cached_discovery(catalog, target))
            .collect();
    }
    let client = refresh::client();
    let results: Vec<_> = stream::iter(targets)
        .map(|target| {
            let client = &client;
            async move {
                let res = escape_llm::catalog::discovery::fetch_discovery(client, &target).await;
                if let Ok(discovered) = &res {
                    let path = escape_llm::catalog::discovery::discovery_cache_path_for(
                        &target.provider_id,
                        &target.base_url,
                    );
                    if let Err(error) =
                        refresh::write_cache_async(&path, &discovered.raw_body).await
                    {
                        tracing::debug!(
                            %error,
                            provider = %target.provider_id,
                            "provider model discovery cache write skipped"
                        );
                    }
                }
                (target, res)
            }
        })
        .buffer_unordered(MAX_DISCOVERY_CONCURRENCY)
        .collect()
        .await;

    let mut reports = Vec::with_capacity(results.len());
    for (target, res) in results {
        let provider_id = target.provider_id.clone();
        match res {
            Ok(discovered) => {
                let applied = escape_llm::catalog::discovery::apply_discovered_models(
                    catalog,
                    &provider_id,
                    discovered.models,
                );
                reports.push(ProviderDiscoveryReport {
                    provider_id,
                    added: applied.added,
                    skipped_existing: applied.skipped_existing,
                    error: None,
                });
            }
            Err(error) => {
                let message = error.to_string();
                tracing::debug!(
                    provider = %provider_id,
                    %message,
                    "provider model discovery failed"
                );
                reports.push(ProviderDiscoveryReport {
                    provider_id,
                    added: 0,
                    skipped_existing: 0,
                    error: Some(message),
                });
            }
        }
    }
    reports
}

fn apply_cached_discovery(
    catalog: &mut Catalog,
    target: &escape_llm::catalog::discovery::DiscoveryTarget,
) -> Option<ProviderDiscoveryReport> {
    let provider_id = target.provider_id.clone();
    let scoped_path =
        escape_llm::catalog::discovery::discovery_cache_path_for(&provider_id, &target.base_url);
    let body = match refresh::read_cache(&scoped_path) {
        None => return None,
        Some(Ok(body)) => body,
        Some(Err(error)) => {
            return Some(ProviderDiscoveryReport {
                provider_id,
                added: 0,
                skipped_existing: 0,
                error: Some(error),
            });
        }
    };
    match escape_llm::catalog::discovery::parse_discovery_body(&body, target) {
        Ok(models) => {
            let applied = escape_llm::catalog::discovery::apply_discovered_models(
                catalog,
                &provider_id,
                models,
            );
            Some(ProviderDiscoveryReport {
                provider_id,
                added: applied.added,
                skipped_existing: applied.skipped_existing,
                error: None,
            })
        }
        Err(error) => Some(ProviderDiscoveryReport {
            provider_id,
            added: 0,
            skipped_existing: 0,
            error: Some(error.to_string()),
        }),
    }
}

fn single_discovery_target(
    catalog: &Catalog,
    provider_id: &str,
    credentials: &[Value],
    config: Option<&escape_config::ConfigService>,
    skip: &BTreeSet<String>,
) -> Option<escape_llm::catalog::discovery::DiscoveryTarget> {
    if skip.contains(provider_id)
        || SPECIALIZED_DISCOVERY_PROVIDERS.contains(&provider_id)
        || provider_id == "google-vertex"
    {
        return None;
    }
    let provider = catalog.provider(provider_id)?;
    let configured_merged = config.map(escape_config::ConfigService::merged);
    let configured_providers = configured_merged
        .as_ref()
        .and_then(|merged| merged.get("providers"))
        .and_then(Value::as_object);
    let cred_integrations: HashSet<&str> = credentials
        .iter()
        .filter_map(|entry| entry.get("integrationID").and_then(Value::as_str))
        .collect();
    if provider.activation == Activation::Disabled
        || config_disables_provider(configured_providers, provider_id)
        || !discovery_provider_available(provider, configured_providers, &cred_integrations)
    {
        return None;
    }
    discovery_target_for(provider, credentials, config, catalog)
}

fn discovery_targets(
    catalog: &Catalog,
    credentials: &[Value],
    config: Option<&escape_config::ConfigService>,
    skip: &BTreeSet<String>,
) -> Vec<escape_llm::catalog::discovery::DiscoveryTarget> {
    let mut targets = Vec::new();
    for provider in catalog.providers_iter() {
        if let Some(target) =
            single_discovery_target(catalog, provider.id.as_str(), credentials, config, skip)
        {
            targets.push(target);
        }
    }
    targets
}

fn config_disables_provider(providers: Option<&Map<String, Value>>, id: &str) -> bool {
    let Some(entry) = providers
        .and_then(|providers| providers.get(id))
        .and_then(Value::as_object)
    else {
        return false;
    };
    if let Some(enabled) = entry.get("enabled").and_then(Value::as_bool) {
        return !enabled;
    }
    if let Some(disabled) = entry.get("disabled").and_then(Value::as_bool) {
        return disabled;
    }
    entry.get("activation").and_then(Value::as_str) == Some("disabled")
}

fn discovery_provider_available(
    provider: &ProviderInfo,
    configured_providers: Option<&Map<String, Value>>,
    cred_integrations: &HashSet<&str>,
) -> bool {
    if configured_providers.is_some_and(|providers| providers.contains_key(&provider.id)) {
        return true;
    }
    if cred_integrations.contains(provider.id.as_str()) {
        return true;
    }
    has_non_empty_env(&provider.env, |name| std::env::var_os(name))
}

fn discovery_target_for(
    provider: &ProviderInfo,
    credentials: &[Value],
    config: Option<&escape_config::ConfigService>,
    catalog: &Catalog,
) -> Option<escape_llm::catalog::discovery::DiscoveryTarget> {
    use escape_llm::catalog::discovery::{DiscoveryApi, DiscoveryAuth, DiscoveryTarget};

    let id = provider.id.as_str();
    let reg = escape_llm::registry::builtin_registry();
    let reg_spec = reg.discovery_spec(id);
    let package = (!provider.package.trim().is_empty())
        .then(|| provider.package.clone())
        .or_else(|| reg_spec.and_then(|spec| spec.package.clone()));
    let api = discovery_api(id, package.as_deref());
    let base_url = discovery_base_url(id, config, catalog)?;
    let mut target = DiscoveryTarget::new(id, api, base_url.clone());
    if let Some(package) = package {
        target = target.with_package(package);
    }
    if let Some(spec) = reg_spec {
        for (name, value) in &spec.extra_headers {
            target = target.with_header(name.clone(), value.clone());
        }
    }
    match resolve_provider_api_key(id, Some(catalog), config, credentials) {
        Some(key) => {
            let auth = match api {
                DiscoveryApi::Anthropic => DiscoveryAuth::Header {
                    name: "x-api-key".to_owned(),
                    value: key.into(),
                },
                DiscoveryApi::Gemini => DiscoveryAuth::Query {
                    name: "key".to_owned(),
                    value: key.into(),
                },
                DiscoveryApi::OpenAiCompatible | DiscoveryApi::OpenRouter => {
                    DiscoveryAuth::Bearer(key.into())
                }
            };
            Some(target.with_auth(auth))
        }
        None if is_local_base_url(&base_url) || api == DiscoveryApi::OpenRouter => Some(target),
        None => {
            tracing::debug!(
                provider = id,
                "provider model discovery skipped: no credential"
            );
            None
        }
    }
}

fn discovery_api(
    provider_id: &str,
    package: Option<&str>,
) -> escape_llm::catalog::discovery::DiscoveryApi {
    use escape_llm::catalog::discovery::DiscoveryApi;

    if let Some(spec) = escape_llm::registry::builtin_registry().discovery_spec(provider_id) {
        return spec.api;
    }
    let package = package.unwrap_or_default().to_ascii_lowercase();
    if provider_id == "openrouter" {
        return DiscoveryApi::OpenRouter;
    }
    if provider_id == "anthropic" || package.contains("@ai-sdk/anthropic") {
        return DiscoveryApi::Anthropic;
    }
    if provider_id == "google" || package.contains("@ai-sdk/google") {
        return DiscoveryApi::Gemini;
    }
    DiscoveryApi::OpenAiCompatible
}

fn discovery_base_url(
    provider_id: &str,
    config: Option<&escape_config::ConfigService>,
    catalog: &Catalog,
) -> Option<String> {
    let candidate = resolve_custom_provider_base_url(provider_id, Some(catalog), config)
        .or_else(|| default_discovery_base_url(provider_id).map(str::to_owned))
        .or_else(|| resolve_provider_base_url(provider_id, Some(catalog), config))?;
    let candidate = candidate.trim().trim_end_matches('/');
    if candidate.is_empty()
        || candidate.contains("${")
        || !(candidate.starts_with("http://") || candidate.starts_with("https://"))
    {
        return None;
    }
    Some(candidate.to_owned())
}

fn default_discovery_base_url(provider_id: &str) -> Option<&'static str> {
    if let Some(spec) = escape_llm::registry::builtin_registry().discovery_spec(provider_id) {
        return Some(spec.base_url.as_str());
    }
    escape_llm::registry::builtin_registry()
        .descriptor(provider_id)
        .and_then(|desc| desc.default_base_url.as_deref())
}

fn is_local_base_url(base_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(base_url) else {
        return false;
    };
    parsed.host().is_some_and(|host| match host {
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
        url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_loopback_http_url_is_not_treated_as_local() {
        assert!(!is_local_base_url("http://example.com/v1"));
        assert!(is_local_base_url("http://127.0.0.1:11434/v1"));
        assert!(is_local_base_url("http://localhost:8080/v1"));
        assert!(is_local_base_url("https://[::1]:8443/v1"));
    }

    #[test]
    fn enabled_true_overrides_inherited_disabled_and_google_oauth_is_skipped() {
        let mut providers = Map::new();
        providers.insert(
            "custom".to_owned(),
            serde_json::json!({"disabled": true, "enabled": true}),
        );
        assert!(!config_disables_provider(Some(&providers), "custom"));
        providers.insert("off".to_owned(), serde_json::json!({"disabled": true}));
        assert!(config_disables_provider(Some(&providers), "off"));

        let creds = vec![serde_json::json!({
            "integrationID": "google",
            "active": true,
            "value": { "type": "oauth", "access": "ya29.consumer-oauth" }
        })];
        assert_eq!(resolve_provider_api_key("google", None, None, &creds), None);
    }
}
