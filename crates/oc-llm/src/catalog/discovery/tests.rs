use super::fetch::{anthropic_models_url, endpoint, inference_base_url, redact_url};
use super::*;

#[test]
fn provider_slugs_stay_inside_the_data_directory() {
    assert_eq!(sanitize_provider_slug("zai-coding-plan"), "zai-coding-plan");
    assert_eq!(sanitize_provider_slug("a/b"), "a-b");
    assert_eq!(sanitize_provider_slug("a b:c"), "a-b-c");
    assert_eq!(sanitize_provider_slug(""), "provider");
    assert_eq!(sanitize_provider_slug(".."), "..");
}

#[test]
fn url_redaction_drops_query_credentials() {
    assert_eq!(
        redact_url("https://generativelanguage.googleapis.com/v1beta/models?key=secret"),
        "https://generativelanguage.googleapis.com/v1beta/models"
    );
}

#[test]
fn endpoint_joins_without_double_slashes() {
    assert_eq!(
        endpoint("https://api.example.com/v1/", "/models"),
        "https://api.example.com/v1/models"
    );
}

#[test]
fn anthropic_urls_keep_one_version_segment() {
    assert_eq!(
        anthropic_models_url("https://api.anthropic.com"),
        "https://api.anthropic.com/v1/models"
    );
    assert_eq!(
        anthropic_models_url("https://api.anthropic.com/v1"),
        "https://api.anthropic.com/v1/models"
    );
}

#[test]
fn inference_base_url_normalizes_anthropic_version() {
    let mut target = target(DiscoveryApi::Anthropic, "https://api.anthropic.com");
    assert_eq!(inference_base_url(&target), "https://api.anthropic.com/v1");
    target.base_url = "https://proxy.example.com/anthropic/v1".to_owned();
    assert_eq!(
        inference_base_url(&target),
        "https://proxy.example.com/anthropic/v1"
    );
}

#[test]
fn discovery_cache_path_for_isolates_distinct_base_urls() {
    let a = discovery_cache_path_for("openai", "https://api.openai.com/v1");
    let b = discovery_cache_path_for("openai", "https://proxy.example.com/v1/");
    let b_same = discovery_cache_path_for("openai", "https://proxy.example.com/v1");
    assert_ne!(a, b);
    assert_eq!(b, b_same);
}

fn target(api: DiscoveryApi, base_url: &str) -> DiscoveryTarget {
    DiscoveryTarget {
        provider_id: "test".to_owned(),
        api,
        base_url: base_url.to_owned(),
        package: None,
        auth: None,
        extra_headers: Vec::new(),
    }
}
