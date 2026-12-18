use super::*;
use escape_llm::FailureKind;
use escape_store::NewCredential;
use serde_json::json;

fn entry(
    provider: &str,
    credential: Option<&str>,
    until_ms: i64,
    kind: FailureKind,
) -> KeyHealthEntry {
    KeyHealthEntry {
        provider: provider.to_owned(),
        credential_id: credential.map(str::to_owned),
        until_ms,
        kind,
        failures: 2,
    }
}

#[test]
fn no_cooldown_means_no_prompt_block() {
    let totals = BTreeMap::new();
    assert!(
        block_from(&[], &totals).is_none(),
        "a healthy pool injects no block"
    );
}

#[test]
fn a_cooling_key_names_the_provider_and_says_cooling() {
    let cooling = vec![entry(
        "opencode-go",
        Some("cred_backup"),
        1_794_709_019_047,
        FailureKind::Quota,
    )];
    let mut totals = BTreeMap::new();
    totals.insert("opencode-go".to_owned(), 2);
    let text = block_from(&cooling, &totals).expect("block");
    assert!(text.starts_with("<key-health>"), "{text}");
    assert!(text.contains("opencode-go"), "{text}");
    assert!(text.contains("cooling"), "{text}");
    assert!(text.contains("1 key for"), "{text}");
    assert!(text.contains("1 key remains usable"), "{text}");
    assert!(text.ends_with("</key-health>"), "{text}");
    assert!(
        !text.contains("cred_backup"),
        "the block never names a credential id: {text}"
    );
    assert!(text.chars().count() <= MAX_BLOCK_CHARS, "{text}");
}

#[tokio::test]
async fn stored_key_material_never_reaches_the_tool_data() {
    let store = Store::open_memory().await.expect("store");
    store
        .create_credential(NewCredential {
            id: Some("cred_primary".to_owned()),
            integration_id: "test".to_owned(),
            label: Some("Primary".to_owned()),
            value: json!({"type": "key", "key": "sk-sentinel-9f3c"}),
            active: Some(true),
        })
        .await
        .expect("credential");
    let pool = KeyPool::new();
    pool.mark("test", Some("cred_primary"), FailureKind::Quota, 1_000);
    let env = |_provider: &str| true;

    let providers = collect_key_health(&store, &pool, &env, None, 2_000)
        .await
        .expect("providers");
    assert_eq!(providers.len(), 1);
    let keys = &providers[0].keys;
    assert_eq!(keys.len(), 2, "stored key plus the environment slot");
    assert_eq!(keys[0].credential_id.as_deref(), Some("cred_primary"));
    assert_eq!(keys[0].label.as_deref(), Some("Primary"));
    assert!(keys[0].active);
    assert!(keys[0].limited);
    assert_eq!(keys[0].kind.as_deref(), Some("quota"));
    assert_eq!(keys[0].failures, Some(1));
    assert_eq!(
        keys[1].credential_id, None,
        "the environment key owns no credential row"
    );
    assert_eq!(keys[1].source.as_deref(), Some("env"));
    assert!(!keys[1].limited);

    let rendered = format!("{providers:?}");
    assert!(
        !rendered.contains("sk-sentinel"),
        "key material stays out of the tool data: {rendered}"
    );
}

#[tokio::test]
async fn a_provider_filter_returns_only_that_provider() {
    let store = Store::open_memory().await.expect("store");
    for (id, integration) in [("cred_a", "alpha"), ("cred_b", "beta")] {
        store
            .create_credential(NewCredential {
                id: Some(id.to_owned()),
                integration_id: integration.to_owned(),
                label: None,
                value: json!({"type": "key", "key": "sk-secret"}),
                active: Some(true),
            })
            .await
            .expect("credential");
    }
    let pool = KeyPool::new();
    let env = |_provider: &str| false;
    let all = collect_key_health(&store, &pool, &env, None, 1_000)
        .await
        .expect("providers");
    assert_eq!(all.len(), 2, "both integrations are listed");
    let filtered = collect_key_health(&store, &pool, &env, Some("beta"), 1_000)
        .await
        .expect("providers");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].provider_id, "beta");
    assert_eq!(filtered[0].keys[0].label.as_deref(), Some("default"));
}
