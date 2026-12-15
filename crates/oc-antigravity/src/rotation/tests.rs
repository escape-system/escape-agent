use super::*;
use crate::config::{HealthScoreConfig, TokenBucketConfig};

#[test]
fn parses_rpc_and_human_durations() {
    assert_eq!(parse_duration_ms("500ms"), Some(500));
    assert_eq!(parse_duration_ms("2.5s"), Some(2500));
    assert_eq!(parse_duration_ms("1h2m3s"), Some(3_723_000));
    assert_eq!(parse_duration_ms("45"), Some(45_000));
}

#[test]
fn extracts_retry_delay_from_google_error_json() {
    let body = r#"{
            "error": {
                "code": 429,
                "message": "Your quota will reset after 2m30s.",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.RetryInfo",
                    "retryDelay": "42s"
                }]
            }
        }"#;
    assert_eq!(extract_retry_info_from_body(body, None, None), Some(42_000));
    assert_eq!(
        parse_rate_limit_reason(429, "MODEL_CAPACITY_EXHAUSTED"),
        RateLimitReason::QuotaExhausted
    );
}

#[test]
fn resource_exhausted_is_quota() {
    // The exact in-band sentence Antigravity returns inside an HTTP 200 stream.
    assert_eq!(
        parse_rate_limit_reason(429, "Resource has been exhausted (e.g. check quota)."),
        RateLimitReason::QuotaExhausted
    );
    assert_eq!(
        parse_rate_limit_reason(429, "RESOURCE_EXHAUSTED"),
        RateLimitReason::QuotaExhausted
    );
    assert_eq!(
        parse_rate_limit_reason(429, "MODEL_CAPACITY_EXHAUSTED"),
        RateLimitReason::QuotaExhausted
    );
    // Status 200 keeps working: in-band frames arrive on OK responses.
    assert_eq!(
        parse_rate_limit_reason(200, "Resource has been exhausted (e.g. check quota)."),
        RateLimitReason::QuotaExhausted
    );
    // Burst ceilings are NOT demoted to quota.
    assert_eq!(
        parse_rate_limit_reason(429, "too many requests"),
        RateLimitReason::RateLimitExceeded
    );
    assert_eq!(
        parse_rate_limit_reason(429, "RATE_LIMIT_EXCEEDED"),
        RateLimitReason::RateLimitExceeded
    );
}

#[test]
fn health_and_token_bucket_score_prefers_healthier_account() {
    let mut health = HealthScoreTracker::new(HealthScoreConfig::default());
    let mut buckets = TokenBucketTracker::new(TokenBucketConfig::default());
    let now = 1_700_000_000_000;

    health.record_rate_limit("acct-a", now);
    health.record_rate_limit("acct-a", now);
    health.record_success("acct-b", now);

    let picked = select_hybrid_account(
        &[
            HybridCandidate {
                index: 0,
                key: "acct-a",
                last_used_ms: now - 10_000,
                is_sticky: true,
            },
            HybridCandidate {
                index: 1,
                key: "acct-b",
                last_used_ms: now - 10_000,
                is_sticky: false,
            },
        ],
        &mut health,
        &mut buckets,
        100,
        50,
        now,
    );
    assert_eq!(picked, Some(1));
}
