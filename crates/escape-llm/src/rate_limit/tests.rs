use super::*;

#[test]
fn gcra_rpm_allows_burst_and_delays_excess() {
    let limiter = ProviderRateLimiter::new();
    limiter.set_policy("google", RateLimitPolicy::new(2, 0, None));
    assert_eq!(
        limiter.check_once("google", "google:default", 10, 0.0),
        RateLimitDecision::Allowed
    );
    assert_eq!(
        limiter.check_once("google", "google:default", 10, 0.0),
        RateLimitDecision::Allowed
    );
    assert!(matches!(
        limiter.check_once("google", "google:default", 10, 0.0),
        RateLimitDecision::Delay {
            reason: "proactive GCRA RPM limit",
            ..
        }
    ));
}

#[test]
fn sliding_spend_velocity_cap_blocks_excess_in_window() {
    let limiter = ProviderRateLimiter::new();
    limiter.set_policy("google", RateLimitPolicy::new(1_000, 0, Some(10.0)));
    limiter.record_spend("google", "key1", 9.0);
    assert!(matches!(
        limiter.check_once("google", "google:key1", 10, 2.0),
        RateLimitDecision::Delay {
            reason: "Tier 1 10-minute spend velocity cap",
            ..
        }
    ));
    assert_eq!(
        limiter.check_once("google", "google:key1", 10, 0.5),
        RateLimitDecision::Allowed
    );
}

#[tokio::test]
async fn acquire_inflight_spend_is_released_on_drop_and_not_double_counted() {
    let limiter = ProviderRateLimiter::new();
    limiter.set_policy("google", RateLimitPolicy::new(1_000, 0, Some(10.0)));

    // Repeated read-only `check_once` calls must not charge spend.
    for _ in 0..5 {
        assert_eq!(
            limiter.check_once("google", "google:key1", 10, 4.0),
            RateLimitDecision::Allowed
        );
    }

    // Acquiring a permit reserves estimated in-flight spend until dropped.
    let permit = limiter.acquire("google", "key1", 10, 7.0).await;
    assert!(matches!(
        limiter.check_once("google", "google:key1", 10, 4.0),
        RateLimitDecision::Delay {
            reason: "Tier 1 10-minute spend velocity cap (in-flight)",
            ..
        }
    ));

    // Dropping the permit frees the temporary hold so settlement reflects actual cost once.
    drop(permit);
    limiter.record_spend("google", "key1", 6.0);
    assert_eq!(
        limiter.check_once("google", "google:key1", 10, 3.5),
        RateLimitDecision::Allowed
    );
    assert!(matches!(
        limiter.check_once("google", "google:key1", 10, 4.5),
        RateLimitDecision::Delay {
            reason: "Tier 1 10-minute spend velocity cap",
            ..
        }
    ));
}
