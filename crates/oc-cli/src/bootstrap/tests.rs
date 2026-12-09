use super::antigravity_legacy_oauth_enabled;

#[test]
fn antigravity_legacy_oauth_defaults_false_and_requires_explicit_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = oc_config::ConfigService::load(oc_config::LoadOptions {
        directory: dir.path().to_path_buf(),
        env: std::collections::HashMap::new(),
    })
    .unwrap();
    assert!(!antigravity_legacy_oauth_enabled(&cfg));

    let opt_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        opt_dir.path().join("opencode.json"),
        r#"{"antigravity":{"allow_legacy_consumer_oauth":true}}"#,
    )
    .unwrap();
    let opt_cfg = oc_config::ConfigService::load(oc_config::LoadOptions {
        directory: opt_dir.path().to_path_buf(),
        env: std::collections::HashMap::new(),
    })
    .unwrap();
    assert!(antigravity_legacy_oauth_enabled(&opt_cfg));
}
