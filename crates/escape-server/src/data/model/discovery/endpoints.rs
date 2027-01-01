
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
