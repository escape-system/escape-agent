use super::*;
use crate::config::{AccountSelectionStrategy, AntigravityConfig};
use crate::constants::HeaderStyle;
use crate::rotation::RateLimitReason;
use crate::storage::{AccountMetadataV4, AccountStorageV4, CachedAccountQuota};
use std::collections::HashMap;

fn sample_account(email: &str, token: &str) -> AccountMetadataV4 {
    AccountMetadataV4 {
        email: Some(email.to_owned()),
        label: None,
        refresh_token: token.to_owned(),
        project_id: Some("p-1".to_owned()),
        managed_project_id: None,
        added_at: 1000,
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
    }
}

#[test]
fn sticky_cursor_stays_on_active_account_until_rate_limited() {
    let cfg = AntigravityConfig {
        account_selection_strategy: AccountSelectionStrategy::Sticky,
        ..Default::default()
    };
    let mut mgr = AccountManager::from_storage(None, AccountStorageV4::default(), cfg);

    mgr.upsert_account(sample_account("a@ex.com", "t-a"), true)
        .expect("add a");
    mgr.upsert_account(sample_account("b@ex.com", "t-b"), false)
        .expect("add b");

    let now = 10_000;
    let first = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "gemini-3.1-pro",
            now,
            &[],
        )
        .expect("select 1");
    assert_eq!(first.index, 0);

    mgr.mark_rate_limited(
        0,
        ModelFamily::Gemini,
        HeaderStyle::Antigravity,
        Some("gemini-3.1-pro"),
        RateLimitReason::QuotaExhausted,
        Some(30_000),
        now,
    )
    .expect("mark limit");

    let second = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "gemini-3.1-pro",
            now + 1000,
            &[],
        )
        .expect("select 2");
    assert_eq!(second.index, 1);

    // Claude family remains independent and can still use account 0!
    let claude = mgr
        .select_for_request(
            ModelFamily::Claude,
            HeaderStyle::Antigravity,
            "claude-sonnet-4-6",
            now + 1000,
            &[],
        )
        .expect("select claude");
    assert_eq!(claude.index, 0);

    // An independent Gemini model pool (e.g. `gemini-4-argon`) on account 0 also stays usable!
    assert!(!mgr.is_rate_limited(
        0,
        ModelFamily::Gemini,
        HeaderStyle::Antigravity,
        Some("antigravity-gemini-4-argon#high"),
        now + 1000,
    ));
    let argon = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "antigravity-gemini-4-argon#high",
            now + 1000,
            &[1],
        )
        .expect("select argon on account 0");
    assert_eq!(argon.index, 0);
}

#[test]
fn soft_quota_spares_account_when_healthy_peer_exists_and_fails_open_otherwise() {
    use crate::QuotaGroupSnapshot;
    let cfg = AntigravityConfig {
        account_selection_strategy: AccountSelectionStrategy::Sticky,
        soft_quota_threshold_percent: 90,
        soft_quota_cache_ttl_minutes: 10,
        ..Default::default()
    };
    let mut mgr = AccountManager::from_storage(None, AccountStorageV4::default(), cfg);
    mgr.upsert_account(sample_account("hot@ex.com", "t-hot"), true)
        .expect("add hot");
    mgr.upsert_account(sample_account("cool@ex.com", "t-cool"), false)
        .expect("add cool");

    let now = 1_700_000_000_000;
    let mut hot_quota = CachedAccountQuota {
        updated_at: now - 10_000,
        ..CachedAccountQuota::default()
    };
    hot_quota.groups.insert(
        "pool:gemini-4-hydrogen".to_owned(),
        QuotaGroupSnapshot {
            used_percent: Some(95.0),
            remaining_fraction: Some(0.05),
            reset_time_ms: None,
            ..QuotaGroupSnapshot::default()
        },
    );
    mgr.update_quota_snapshot(0, hot_quota, None)
        .expect("hot quota");

    let mut cool_quota = CachedAccountQuota {
        updated_at: now - 10_000,
        ..CachedAccountQuota::default()
    };
    cool_quota.groups.insert(
        "pool:gemini-4-hydrogen".to_owned(),
        QuotaGroupSnapshot {
            used_percent: Some(20.0),
            remaining_fraction: Some(0.80),
            reset_time_ms: None,
            ..QuotaGroupSnapshot::default()
        },
    );
    mgr.update_quota_snapshot(1, cool_quota, None)
        .expect("cool quota");

    // With a healthy peer below soft-quota threshold, account 0 is spared.
    let picked = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "antigravity-gemini-4-hydrogen",
            now,
            &[],
        )
        .expect("cool peer selected");
    assert_eq!(picked.index, 1);

    // Once no fresh peer exists (rate-limited or single account), soft-quota fails open
    // instead of locking out remaining upstream headroom.
    mgr.mark_rate_limited(
        1,
        ModelFamily::Gemini,
        HeaderStyle::Antigravity,
        Some("antigravity-gemini-4-hydrogen"),
        RateLimitReason::QuotaExhausted,
        Some(30_000),
        now,
    )
    .expect("limit cool");

    let fallback = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "antigravity-gemini-4-hydrogen",
            now + 1000,
            &[],
        )
        .expect("soft-quota account fails open when no fresh peer exists");
    assert_eq!(fallback.index, 0);

    // Excluded accounts and hard rate limits still block selection.
    assert!(
        mgr.select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "antigravity-gemini-4-hydrogen",
            now + 1000,
            &[0],
        )
        .is_none()
    );
}

#[test]
fn select_for_request_preferred_picks_requested_credential_and_falls_back() {
    let mut first = sample_account("first@example.com", "rt-1");
    first.store_credential_id = Some("cred_1".to_owned());
    let mut second = sample_account("second@example.com", "rt-2");
    second.store_credential_id = Some("cred_2".to_owned());
    let storage = AccountStorageV4 {
        version: 4,
        accounts: vec![first, second],
        active_index: 0,
        active_index_by_family: HashMap::new(),
    };
    let cfg = AntigravityConfig {
        account_selection_strategy: AccountSelectionStrategy::Sticky,
        ..Default::default()
    };
    let mut mgr = AccountManager::from_storage(None, storage, cfg);
    let now = 2_000_000;

    let chosen = mgr
        .select_for_request_preferred(
            ModelFamily::Claude,
            HeaderStyle::Antigravity,
            "antigravity-claude-sonnet-4-5",
            now,
            &[],
            Some("cred_2"),
        )
        .expect("preferred account chosen");
    assert_eq!(chosen.index, 1);

    let fallback = mgr
        .select_for_request_preferred(
            ModelFamily::Claude,
            HeaderStyle::Antigravity,
            "antigravity-claude-sonnet-4-5",
            now,
            &[1],
            Some("cred_2"),
        )
        .expect("falls back when preferred account is excluded");
    assert_eq!(fallback.index, 0);
}

#[test]
fn soft_quota_group_classifies_helium_as_gemini_flash() {
    assert_eq!(
        soft_quota_group(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "antigravity-gemini-4-helium"
        ),
        "gemini-flash"
    );
}
