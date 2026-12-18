use super::antigravity_legacy_oauth_enabled;

#[test]
fn antigravity_legacy_oauth_defaults_false_and_requires_explicit_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = escape_config::ConfigService::load(escape_config::LoadOptions {
        directory: dir.path().to_path_buf(),
        env: std::collections::HashMap::new(),
    })
    .unwrap();
    assert!(!antigravity_legacy_oauth_enabled(&cfg));

    let opt_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        opt_dir.path().join("escape.json"),
        r#"{"antigravity":{"allow_legacy_consumer_oauth":true}}"#,
    )
    .unwrap();
    let opt_cfg = escape_config::ConfigService::load(escape_config::LoadOptions {
        directory: opt_dir.path().to_path_buf(),
        env: std::collections::HashMap::new(),
    })
    .unwrap();
    assert!(antigravity_legacy_oauth_enabled(&opt_cfg));
}

#[test]
fn load_initial_catalog_sync_builds_builtin_providers_via_registry_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = escape_config::ConfigService::load(escape_config::LoadOptions {
        directory: dir.path().to_path_buf(),
        env: std::collections::HashMap::new(),
    })
    .unwrap();
    let catalog = super::load_initial_catalog_sync(&cfg).expect("initial catalog");
    assert!(
        catalog.provider("anthropic").is_some(),
        "anthropic present in catalog"
    );
    assert!(
        catalog.provider("nous").is_some(),
        "builtin nous provider injected by registry pipeline"
    );
    assert!(
        catalog.model("google", "gemini-3.1-pro-preview").is_some(),
        "frontier google model overlaid by registry pipeline"
    );
}

#[test]
fn configure_provider_rate_limits_accepts_config_and_applies_registry_defaults() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("escape.json"),
        r#"{
            "providers": {
                "openai": {
                    "rate_limit": { "rpm": 60, "tpm": 120000, "max_concurrent": 4 }
                }
            }
        }"#,
    )
    .unwrap();
    let cfg = escape_config::ConfigService::load(escape_config::LoadOptions {
        directory: dir.path().to_path_buf(),
        env: std::collections::HashMap::new(),
    })
    .unwrap();
    let client = escape_llm::LlmClient::new().expect("llm client");
    super::configure_provider_rate_limits(&client, &cfg);
    let decision = client
        .rate_limiter()
        .check_once("openai", "default", 10, 0.0);
    assert!(matches!(decision, escape_llm::RateLimitDecision::Allowed));
    let over_tpm = client
        .rate_limiter()
        .check_once("openai", "default", 200_000, 0.0);
    assert!(!matches!(over_tpm, escape_llm::RateLimitDecision::Allowed));
}
