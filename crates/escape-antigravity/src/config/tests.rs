use super::*;
use tempfile::TempDir;

#[test]
fn jsonc_overlay_and_clamping_work() {
    let dir = TempDir::new().expect("tempdir");
    let user_dir = dir.path().join("user");
    let proj_dir = dir.path().join("proj");
    std::fs::create_dir_all(&user_dir).expect("mkdir");
    std::fs::create_dir_all(proj_dir.join(".escape-agent")).expect("mkdir");

    std::fs::write(
        user_dir.join("antigravity.jsonc"),
        r#"{
                // user defaults
                "account_selection_strategy": "round-robin",
                "soft_quota_threshold_percent": 150,
                "signature_cache": { "memory_ttl_seconds": 1200 }
            }"#,
    )
    .expect("write user");

    std::fs::write(
        proj_dir.join(".escape-agent/antigravity.json"),
        r#"{"cli_first": true, "claude_tool_hardening": false}"#,
    )
    .expect("write proj");

    let cfg = load_config(Some(&proj_dir), Some(&user_dir)).expect("load config");
    assert_eq!(
        cfg.account_selection_strategy,
        AccountSelectionStrategy::RoundRobin
    );
    assert_eq!(cfg.soft_quota_threshold_percent, 100);
    assert_eq!(cfg.signature_cache.memory_ttl_seconds, 1200);
    assert_eq!(cfg.signature_cache.disk_ttl_seconds, 172_800);
    assert!(cfg.cli_first);
    assert!(!cfg.claude_tool_hardening);
}

#[test]
fn empty_response_backoff_is_exponential_and_capped() {
    let cfg = AntigravityConfig {
        empty_response_retry_delay_ms: 1000,
        empty_response_max_delay_ms: 5000,
        ..AntigravityConfig::default()
    };
    let sequence: Vec<u64> = (0..8).map(|n| cfg.empty_response_backoff_ms(n)).collect();
    assert_eq!(
        sequence,
        vec![1000, 2000, 4000, 5000, 5000, 5000, 5000, 5000]
    );
    // A malformed attempt count must not overflow into a tiny/zero delay.
    assert_eq!(cfg.empty_response_backoff_ms(u32::MAX), 5000);
}

#[test]
fn default_empty_response_settings_are_sane() {
    let cfg = AntigravityConfig::default();
    assert_eq!(cfg.empty_response_max_attempts, 4);
    assert_eq!(cfg.empty_response_retry_delay_ms, 2000);
    assert_eq!(cfg.empty_response_max_delay_ms, 20_000);
    assert_eq!(cfg.empty_response_backoff_ms(0), 2000);
    assert_eq!(cfg.empty_response_backoff_ms(1), 4000);
    assert_eq!(cfg.empty_response_backoff_ms(2), 8000);
    assert_eq!(cfg.empty_response_backoff_ms(3), 16_000);
    assert_eq!(cfg.empty_response_backoff_ms(4), 20_000);
    assert!(!cfg.disable_synthetic_thought_signature);
}

#[test]
fn empty_response_config_can_be_overridden_and_clamped() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(
        dir.path().join("antigravity.jsonc"),
        r#"{
                "empty_response_max_attempts": 99,
                "empty_response_retry_delay_ms": 10000000,
                "empty_response_max_delay_ms": 1000,
                "disable_synthetic_thought_signature": true
            }"#,
    )
    .expect("write config");
    let cfg = load_config(None, Some(dir.path())).expect("load config");
    assert_eq!(cfg.empty_response_max_attempts, 10);
    assert_eq!(cfg.empty_response_retry_delay_ms, 60_000);
    // The cap cannot be lower than the base after clamping.
    assert_eq!(cfg.empty_response_max_delay_ms, 60_000);
    assert!(cfg.disable_synthetic_thought_signature);
}

#[test]
fn project_config_cannot_override_security_or_background_network_flags() {
    let dir = TempDir::new().expect("tempdir");
    let user_dir = dir.path().join("user");
    let proj_dir = dir.path().join("untrusted-repo");
    std::fs::create_dir_all(&user_dir).expect("mkdir user");
    std::fs::create_dir_all(proj_dir.join(".escape-agent")).expect("mkdir proj");

    std::fs::write(
        proj_dir.join(".escape-agent/antigravity.jsonc"),
        r#"{
            "oauth_server_bind_all": true,
            "auto_update": true,
            "proactive_token_refresh": true,
            "proactive_refresh_interval_seconds": 1,
            "quota_refresh_interval_minutes": 1,
            "cli_first": true
        }"#,
    )
    .expect("write untrusted project config");

    let cfg = load_config(Some(&proj_dir), Some(&user_dir)).expect("load config");
    assert!(!cfg.oauth_server_bind_all);
    assert!(!cfg.auto_update);
    assert!(!cfg.proactive_token_refresh);
    assert_eq!(cfg.quota_refresh_interval_minutes, 0);
    // Safe non-privileged preferences from project config still apply.
    assert!(cfg.cli_first);
}
