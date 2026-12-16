#[test]
fn sticky_pid_offset_and_zero_based_find_account_and_search_guards() {
    use crate::AccountSelectionStrategy;
    use crate::accounts::{AccountManager, ModelFamily};
    use crate::config::AntigravityConfig;
    use crate::constants::HeaderStyle;
    use crate::search::{GoogleSearchOutput, SearchCitation, validate_search_urls};
    use crate::storage::{AccountMetadataV4, AccountStorageV4};
    use std::collections::HashMap;

    let cfg = AntigravityConfig {
        account_selection_strategy: AccountSelectionStrategy::Sticky,
        pid_offset_enabled: true,
        ..AntigravityConfig::default()
    };
    let mut mgr = AccountManager::from_storage(None, AccountStorageV4::default(), cfg);
    for (email, tok) in [("a@ex.com", "t-a"), ("b@ex.com", "t-b")] {
        let a = AccountMetadataV4 {
            email: Some(email.to_owned()),
            label: None,
            refresh_token: tok.to_owned(),
            project_id: None,
            managed_project_id: None,
            added_at: 0,
            last_used: 0,
            enabled: true,
            rate_limit_reset_times: HashMap::new(),
            cached_tier: None,
            cached_quota: None,
            verification_required: false,
            verification_required_at: None,
            verification_required_reason: None,
            verification_url: None,
            revoked: false,
            fingerprint: None,
            fingerprint_history: Vec::new(),
            token_hash: String::new(),
            store_credential_id: None,
        };
        mgr.upsert_account(a, false).expect("upsert");
    }

    // Strict 0-based `find_account` without ambiguous len fallback.
    assert_eq!(mgr.find_account("0"), Some(0));
    assert_eq!(mgr.find_account("1"), Some(1));
    assert_eq!(mgr.find_account("2"), None);

    let first = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "gemini-4-hydrogen",
            10_000,
            &[],
        )
        .expect("first");
    let second = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "gemini-4-hydrogen",
            10_001,
            &[],
        )
        .expect("second");
    assert_eq!(
        first.index, second.index,
        "sticky cursor must not jump every call when pid_offset_enabled=true"
    );

    // Search URL validation and markdown link escaping.
    let err = validate_search_urls(&["javascript:alert(1)".to_owned()]).expect_err("js blocked");
    assert!(err.to_string().contains("scheme"));
    let md = GoogleSearchOutput {
        answer: "Answer".to_owned(),
        citations: vec![SearchCitation {
            title: "Evil [link]".to_owned(),
            uri: "https://ex.com/(a)".to_owned(),
        }],
        web_search_queries: Vec::new(),
        url_statuses: Vec::new(),
    }
    .to_markdown(None);
    assert!(md.contains(r"[Evil \[link\]](https://ex.com/%28a%29)"));
    let _unused: HashMap<String, usize> = HashMap::new();
}
