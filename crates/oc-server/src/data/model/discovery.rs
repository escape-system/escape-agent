use std::collections::BTreeSet;

use oc_antigravity::ANTIGRAVITY_PROVIDER_ID;
use oc_llm::catalog::refresh;
use oc_llm::{Activation, Catalog, ProviderInfo};
use serde_json::Value;

use crate::AppState;
use crate::data::quotas::{resolve_provider_api_key, resolve_provider_base_url};

use super::availability::{has_non_empty_env, load_credentials};

const SPECIALIZED_DISCOVERY_PROVIDERS: [&str; 3] = [
    "opencode",
    refresh::OPENCODE_GO_PROVIDER_ID,
    refresh::NOUS_PROVIDER_ID,
];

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
    let mut skip = BTreeSet::new();
    if state.antigravity().is_some() {
        skip.insert(ANTIGRAVITY_PROVIDER_ID.to_owned());
    }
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
    config: Option<&oc_config::ConfigService>,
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
    config: Option<&oc_config::ConfigService>,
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
    let client = refresh::transient_client();
    let mut reports = Vec::with_capacity(targets.len());
    for target in &targets {
        let provider_id = target.provider_id.clone();
        match oc_llm::catalog::discovery::fetch_discovery(&client, target).await {
            Ok(discovered) => {
                let path = oc_llm::catalog::discovery::discovery_cache_path(&provider_id);
                if let Err(error) = refresh::write_cache(&path, &discovered.raw_body) {
                    tracing::debug!(
                        %error,
                        provider = %provider_id,
                        "provider model discovery cache write skipped"
                    );
                }
                let applied = oc_llm::catalog::discovery::apply_discovered_models(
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
    target: &oc_llm::catalog::discovery::DiscoveryTarget,
) -> Option<ProviderDiscoveryReport> {
    let provider_id = target.provider_id.clone();
    let body = match refresh::read_cache(&oc_llm::catalog::discovery::discovery_cache_path(
        &provider_id,
    )) {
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
    match oc_llm::catalog::discovery::parse_discovery_body(&body, target) {
        Ok(models) => {
            let applied =
                oc_llm::catalog::discovery::apply_discovered_models(catalog, &provider_id, models);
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

fn discovery_targets(
    catalog: &Catalog,
    credentials: &[Value],
    config: Option<&oc_config::ConfigService>,
    skip: &BTreeSet<String>,
) -> Vec<oc_llm::catalog::discovery::DiscoveryTarget> {
    let mut targets = Vec::new();
    for provider in catalog.providers() {
        let id = provider.id.as_str();
        if skip.contains(id) || SPECIALIZED_DISCOVERY_PROVIDERS.contains(&id) {
            continue;
        }
        if provider.activation == Activation::Disabled || config_disables_provider(config, id) {
            continue;
        }
        if id == "google-vertex" || !discovery_provider_available(&provider, credentials, config) {
            continue;
        }
        if let Some(target) = discovery_target_for(&provider, credentials, config, catalog) {
            targets.push(target);
        }
    }
    targets
}

fn config_disables_provider(config: Option<&oc_config::ConfigService>, id: &str) -> bool {
    let Some(entry) = config
        .and_then(|config| config.merged().get("providers"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(id))
        .and_then(Value::as_object)
    else {
        return false;
    };
    if entry.get("disabled").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if entry.get("enabled").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    entry.get("activation").and_then(Value::as_str) == Some("disabled")
}

fn discovery_provider_available(
    provider: &ProviderInfo,
    credentials: &[Value],
    config: Option<&oc_config::ConfigService>,
) -> bool {
    if config
        .and_then(|config| config.merged().get("providers"))
        .and_then(Value::as_object)
        .is_some_and(|providers| providers.contains_key(&provider.id))
    {
        return true;
    }
    if credentials.iter().any(|entry| {
        entry.get("integrationID").and_then(Value::as_str) == Some(provider.id.as_str())
    }) {
        return true;
    }
    has_non_empty_env(&provider.env, |name| std::env::var_os(name))
}

fn discovery_target_for(
    provider: &ProviderInfo,
    credentials: &[Value],
    config: Option<&oc_config::ConfigService>,
    catalog: &Catalog,
) -> Option<oc_llm::catalog::discovery::DiscoveryTarget> {
    use oc_llm::catalog::discovery::{DiscoveryApi, DiscoveryAuth, DiscoveryTarget};

    let id = provider.id.as_str();
    let reg = oc_llm::registry::builtin_registry();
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
) -> oc_llm::catalog::discovery::DiscoveryApi {
    use oc_llm::catalog::discovery::DiscoveryApi;

    if let Some(spec) = oc_llm::registry::builtin_registry().discovery_spec(provider_id) {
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
    config: Option<&oc_config::ConfigService>,
    catalog: &Catalog,
) -> Option<String> {
    let from_config = config
        .and_then(|config| {
            config
                .merged()
                .pointer(&format!("/providers/{provider_id}/settings/baseURL"))
                .or_else(|| {
                    config
                        .merged()
                        .pointer(&format!("/providers/{provider_id}/options/baseURL"))
                })
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    let candidate = from_config
        .or_else(|| resolve_provider_base_url(provider_id, Some(catalog), config))
        .or_else(|| default_discovery_base_url(provider_id).map(str::to_owned))?;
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
    if let Some(spec) = oc_llm::registry::builtin_registry().discovery_spec(provider_id) {
        return Some(spec.base_url.as_str());
    }
    oc_llm::registry::builtin_registry()
        .descriptor(provider_id)
        .and_then(|desc| desc.default_base_url.as_deref())
}

fn is_local_base_url(base_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(base_url) else {
        return false;
    };
    if parsed.scheme() == "http" {
        return true;
    }
    parsed.host().is_some_and(|host| match host {
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
        url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
    })
}
