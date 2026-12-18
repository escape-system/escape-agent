use super::*;
use tempfile::TempDir;

#[test]
fn migrates_v1_and_deduplicates_by_email() {
    let v1 = serde_json::json!({
        "version": 1,
        "activeIndex": 0,
        "accounts": [
            {
                "email": "Alice@example.com",
                "refreshToken": "1//old",
                "lastUsed": 100,
                "isRateLimited": true,
                "rateLimitResetTime": 9999
            },
            {
                "email": "alice@example.com",
                "refreshToken": "1//new",
                "lastUsed": 200
            }
        ]
    });
    let migrated = migrate_to_v4(v1).expect("migrate");
    assert_eq!(migrated.version, 4);
    assert_eq!(migrated.accounts.len(), 1);
    assert_eq!(migrated.accounts[0].refresh_token, "1//new");
    assert!(!migrated.accounts[0].token_hash.is_empty());
}

#[test]
fn save_and_load_creates_gitignore_and_atomic_json() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("antigravity-accounts.json");
    let storage = AccountStorageV4 {
        version: 4,
        accounts: vec![AccountMetadataV4 {
            email: Some("bob@example.com".to_owned()),
            label: Some("work".to_owned()),
            refresh_token: "1//bob".to_owned(),
            project_id: Some("p1".to_owned()),
            managed_project_id: None,
            added_at: 1000,
            last_used: 2000,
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
        }],
        active_index: 0,
        active_index_by_family: HashMap::new(),
    };

    save_accounts(&path, &storage).expect("save");
    let loaded = load_accounts(&path).expect("load");
    assert_eq!(loaded.accounts.len(), 1);
    assert_eq!(loaded.accounts[0].token_hash, account_token_hash("1//bob"));
    let gitignore = std::fs::read_to_string(dir.path().join(".gitignore")).expect("gitignore");
    assert!(gitignore.contains("antigravity-accounts.json"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "accounts file must be 0600 on Unix");
    }
}
