use super::*;

fn key(credential_id: Option<&str>, secret: &str) -> PoolKey {
    PoolKey::new(credential_id.map(str::to_owned), secret)
}

#[test]
fn select_drops_cooled_keys_and_keeps_caller_order() {
    let pool = KeyPool::new();
    pool.mark("anthropic", Some("cred_a"), FailureKind::Quota, 1_000);
    let keys = vec![
        key(Some("cred_b"), "secret-b"),
        key(Some("cred_a"), "secret-a"),
        key(None, "secret-env"),
    ];
    let selected = pool.select("anthropic", keys.clone(), 1_000);
    assert_eq!(
        selected,
        vec![key(Some("cred_b"), "secret-b"), key(None, "secret-env"),]
    );
    // The incoming order is preserved exactly, even when the caller lists
    // a cooled key first.
    let selected = pool.select("anthropic", keys, 1_000 + 300_000);
    assert_eq!(
        selected,
        vec![
            key(Some("cred_b"), "secret-b"),
            key(Some("cred_a"), "secret-a"),
            key(None, "secret-env"),
        ],
        "an entry is usable again at exactly until_ms"
    );
}

#[test]
fn select_never_dedupes_identical_key_material() {
    let pool = KeyPool::new();
    let keys = vec![
        key(Some("cred_a"), "same-secret"),
        key(Some("cred_b"), "same-secret"),
    ];
    assert_eq!(pool.select("openai", keys.clone(), 0), keys);
}

#[test]
fn env_keys_are_tracked_separately_from_stored_keys() {
    let pool = KeyPool::new();
    pool.mark("openai", None, FailureKind::RateLimit, 0);
    let keys = vec![key(Some("cred_a"), "secret-a"), key(None, "secret-env")];
    assert_eq!(
        pool.select("openai", keys, 0),
        vec![key(Some("cred_a"), "secret-a")]
    );
    let entries = pool.entries(0);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].provider, "openai");
    assert_eq!(entries[0].credential_id, None);
}

#[test]
fn each_class_uses_its_own_cooldown() {
    for (kind, ttl) in [
        (FailureKind::Quota, 300_000),
        (FailureKind::RateLimit, 60_000),
        (FailureKind::Auth, 1_800_000),
        (FailureKind::Transport, 30_000),
    ] {
        let pool = KeyPool::new();
        pool.mark("google", Some("cred_a"), kind, 1_000);
        let entries = pool.entries(1_000);
        assert_eq!(entries.len(), 1, "{kind} must be recorded");
        assert_eq!(entries[0].until_ms, 1_000 + ttl, "{kind} cooldown");
        assert_eq!(entries[0].kind, kind);
        assert_eq!(entries[0].failures, 1);
    }
}

#[test]
fn model_and_request_scoped_kinds_are_never_marked() {
    let pool = KeyPool::new();
    for kind in [
        FailureKind::ModelUnavailable,
        FailureKind::InvalidRequest,
        FailureKind::EmptyResponse,
        FailureKind::Unknown,
    ] {
        pool.mark("google", Some("cred_a"), kind, 0);
    }
    assert!(
        pool.entries(0).is_empty(),
        "only key-level classes are remembered"
    );
    let keys = vec![key(Some("cred_a"), "secret-a")];
    assert_eq!(
        pool.select("google", keys.clone(), 0),
        keys,
        "a model-level failure leaves the key usable"
    );
}

#[test]
fn shorter_marks_never_shorten_a_longer_cooldown() {
    let pool = KeyPool::new();
    pool.mark("google", Some("cred_a"), FailureKind::Auth, 0);
    pool.mark("google", Some("cred_a"), FailureKind::RateLimit, 1_000);
    let entries = pool.entries(1_000);
    assert_eq!(entries[0].until_ms, 1_800_000);
    assert_eq!(entries[0].kind, FailureKind::Auth);
    assert_eq!(entries[0].failures, 2);
    // An expired entry is always replaced by a fresh window.
    pool.mark("google", Some("cred_a"), FailureKind::RateLimit, 1_800_000);
    let entries = pool.entries(1_800_000);
    assert_eq!(entries[0].until_ms, 1_800_000 + 60_000);
    assert_eq!(entries[0].kind, FailureKind::RateLimit);
    assert_eq!(entries[0].failures, 3);
}

#[test]
fn entries_prune_expired_and_sort() {
    let pool = KeyPool::new();
    pool.mark("zeta", Some("cred_z"), FailureKind::Transport, 0);
    pool.mark("alpha", Some("cred_b"), FailureKind::Quota, 100_000);
    pool.mark("alpha", Some("cred_a"), FailureKind::RateLimit, 100_000);
    let entries = pool.entries(100_000);
    let listed: Vec<(&str, Option<&str>)> = entries
        .iter()
        .map(|entry| (entry.provider.as_str(), entry.credential_id.as_deref()))
        .collect();
    assert_eq!(
        listed,
        vec![("alpha", Some("cred_a")), ("alpha", Some("cred_b"))],
        "expired rows are dropped and the rest sort by provider then id"
    );
}

#[test]
fn clear_forgets_everything() {
    let pool = KeyPool::new();
    pool.mark("openai", Some("cred_a"), FailureKind::Quota, 0);
    assert!(!pool.entries(0).is_empty());
    pool.clear();
    assert!(pool.entries(0).is_empty());
    let keys = vec![key(Some("cred_a"), "secret-a")];
    assert_eq!(pool.select("openai", keys.clone(), 0), keys);
}

#[test]
fn provider_ids_compare_case_insensitively() {
    let pool = KeyPool::new();
    pool.mark(" OpenAI ", Some("cred_a"), FailureKind::Quota, 0);
    let keys = vec![key(Some("cred_a"), "secret-a")];
    assert!(pool.select("openai", keys, 0).is_empty());
}

#[test]
fn debug_redacts_key_material() {
    let rendered = format!("{:?}", key(Some("cred_a"), "sk-super-secret"));
    assert!(!rendered.contains("sk-super-secret"), "got {rendered}");
    assert!(rendered.contains("<redacted>"), "got {rendered}");
    assert!(rendered.contains("cred_a"), "got {rendered}");
}

#[test]
fn pick_balanced_credential_rotates_and_skips_cooling_keys() {
    let pool = KeyPool::new();
    let candidates = vec![Some("cred_a".to_owned()), Some("cred_b".to_owned()), None];
    pool.mark("opencode-go", Some("cred_b"), FailureKind::RateLimit, 1_000);
    let first = pool.pick_balanced_credential("opencode-go", &candidates, 1_000);
    let second = pool.pick_balanced_credential("opencode-go", &candidates, 1_000);
    let third = pool.pick_balanced_credential("opencode-go", &candidates, 1_000);
    assert_eq!(first, Some(Some("cred_a".to_owned())));
    assert_eq!(second, Some(None));
    assert_eq!(third, Some(Some("cred_a".to_owned())));
    assert!(pool.is_cooling("opencode-go", Some("cred_b"), 1_000));
    assert!(!pool.is_cooling("opencode-go", Some("cred_b"), 70_000));
}
