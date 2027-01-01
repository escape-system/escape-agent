
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_is_capped_and_jitterless() {
        let policy = RetryPolicy::fixed(Duration::from_millis(10), Duration::from_millis(50), 10);
        assert_eq!(policy.delay(1, None), Duration::from_millis(10));
        assert_eq!(policy.delay(2, None), Duration::from_millis(20));
        assert_eq!(policy.delay(3, None), Duration::from_millis(40));
        assert_eq!(policy.delay(4, None), Duration::from_millis(50));
    }

    #[test]
    fn retry_after_wins_and_is_capped() {
        let policy = RetryPolicy::fixed(Duration::from_millis(10), Duration::from_millis(50), 10);
        assert_eq!(
            policy.delay(2, Some(Duration::from_millis(100))),
            Duration::from_millis(100)
        );
        // The default cap is one minute: a one-hour hint is clamped, not slept.
        assert_eq!(
            policy.delay(2, Some(Duration::from_secs(3_600))),
            Duration::from_secs(60)
        );
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("0.05"), Some(Duration::from_millis(50)));
    }

    /// Test A: `Retry-After: 28` must produce a delay of at least 28 s, and the
    /// jittered default policy must never undercut the server's instruction.
    #[test]
    fn retry_after_28_seconds_is_honored_in_full() {
        let hint = parse_retry_after("28").expect("delta-seconds form parses");
        assert_eq!(hint, Duration::from_secs(28));

        let policy = RetryPolicy::fixed(Duration::from_millis(10), Duration::from_millis(50), 10);
        assert_eq!(policy.delay(1, Some(hint)), Duration::from_secs(28));
        assert_eq!(policy.delay(9, Some(hint)), Duration::from_secs(28));

        // The shipped policy jitters its own backoff; the hint is a floor there
        // too, so no roll can bring the wait below 28 s.
        let jittered = RetryPolicy::default();
        for _ in 0..200 {
            assert!(
                jittered.delay(1, Some(hint)) >= Duration::from_secs(28),
                "jitter shortened a server hint"
            );
        }
    }

    /// Test B: without the header the delay is today's exponential backoff.
    #[test]
    fn missing_retry_after_falls_back_to_exponential() {
        assert_eq!(parse_retry_after(""), None);
        let policy = RetryPolicy::fixed(Duration::from_millis(10), Duration::from_secs(10), 10);
        for (attempt, expected) in [(1, 10), (2, 20), (3, 40), (4, 80), (5, 160)] {
            assert_eq!(
                policy.delay(attempt, None),
                Duration::from_millis(expected),
                "attempt {attempt}"
            );
        }
        // Exponential growth stops at `max`.
        assert_eq!(policy.delay(30, None), Duration::from_secs(10));
    }

    /// Test C: a malformed or out-of-range hint is ignored, never a zero delay
    /// and never a panic.
    #[test]
    fn malformed_retry_after_is_ignored() {
        for value in [
            "banana",
            "",
            "   ",
            "-1",
            "-0.5",
            "NaN",
            "inf",
            "-inf",
            "28 seconds",
            "Sun, 06 Nov 1994",
            "Thu, 32 Jan 2099 00:00:00 GMT",
            "Thu, 01 Jan 2099 25:00:00 GMT",
        ] {
            assert_eq!(parse_retry_after(value), None, "value {value:?}");
        }
        // A finite-but-huge delta used to panic inside `Duration::from_secs_f64`.
        // `try_from_secs_f64` reports it as an error, so the hint is ignored.
        assert_eq!(parse_retry_after("1e300"), None);
        // An ignored hint leaves the exponential fallback intact.
        let policy = RetryPolicy::fixed(Duration::from_millis(10), Duration::from_millis(50), 10);
        let ignored = parse_retry_after("banana");
        assert_eq!(policy.delay(2, ignored), Duration::from_millis(20));
    }

    /// Test D: an absurd hint is clamped to `max_retry_after`, not slept and not
    /// allowed to overflow.
    #[test]
    fn absurd_retry_after_is_clamped() {
        let policy = RetryPolicy::fixed(Duration::from_millis(10), Duration::from_millis(50), 10);
        let hint = parse_retry_after("100000").expect("100000 s parses");
        assert_eq!(hint, Duration::from_secs(100_000));
        assert_eq!(policy.delay(1, Some(hint)), Duration::from_secs(60));

        // A 100000 s hint is beyond the retryable window (error.rs treats a
        // >60 s 429 hint as "do not retry"), so verify the delay bound directly
        // for a status that is always retryable.
        assert_eq!(
            policy.delay(1, Some(Duration::from_secs(100_000))),
            Duration::from_secs(60)
        );
        assert!(policy.delay(1, Some(Duration::MAX)) <= Duration::from_secs(60));
    }

    /// Test E: the HTTP-date form parses and yields a bounded positive delay; a
    /// date in the past means "retry now".
    #[test]
    fn http_date_form_is_bounded() {
        let future =
            parse_retry_after("Thu, 01 Jan 2099 00:00:00 GMT").expect("IMF-fixdate parses");
        assert!(future > Duration::from_secs(60), "{future:?}");
        let policy = RetryPolicy::fixed(Duration::from_millis(10), Duration::from_millis(50), 10);
        assert_eq!(policy.delay(1, Some(future)), Duration::from_secs(60));

        // Past date: zero, i.e. retry immediately; never a negative duration.
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
        assert!(
            parse_retry_after("Fri, 01 Jan 2100 00:00:00 GMT")
                .is_some_and(|delay| delay > Duration::ZERO)
        );
    }

    #[test]
    fn rfc850_and_asctime_http_dates_and_calendar_validation() {
        // Past RFC 850 and asctime dates yield immediate retry (0).
        assert_eq!(
            parse_retry_after("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
        assert_eq!(
            parse_retry_after("Sun Nov  6 08:49:37 1994"),
            Some(Duration::ZERO)
        );
        // Future asctime date yields positive duration.
        assert!(
            parse_retry_after("Thu Jan  1 00:00:00 2099")
                .is_some_and(|delay| delay > Duration::from_secs(60))
        );
        // Future RFC 850 date within +50 years pivots forward cleanly.
        assert!(
            parse_retry_after("Friday, 01-Jan-49 00:00:00 GMT")
                .is_some_and(|delay| delay > Duration::from_secs(60))
        );
        // Impossible calendar dates are rejected.
        assert_eq!(parse_retry_after("Thu, 31 Feb 2099 00:00:00 GMT"), None);
        assert_eq!(parse_retry_after("Sat, 29 Feb 2099 00:00:00 GMT"), None);
        assert!(
            parse_retry_after("Sun, 29 Feb 2096 00:00:00 GMT")
                .is_some_and(|delay| delay > Duration::ZERO)
        );
    }

    #[test]
    fn openrouter_retry_after_seconds_parses_safely() {
        let numeric = r#"{"error":{"metadata":{"retry_after_seconds":12.5}}}"#;
        assert_eq!(parse_openrouter_retry_after_ms(numeric), Some(12_500));

        let stringy = r#"{"error":{"metadata":{"retry_after_seconds":"3.2"}}}"#;
        assert_eq!(parse_openrouter_retry_after_ms(stringy), Some(3_200));

        for bad in [
            r#"{"error":{"metadata":{"retry_after_seconds":-1}}}"#,
            r#"{"error":{"metadata":{"retry_after_seconds":"NaN"}}}"#,
            r#"{"error":{"metadata":{"retry_after_seconds":1e300}}}"#,
            r#"{"error":{"message":"no metadata"}}"#,
            "not json",
        ] {
            assert_eq!(parse_openrouter_retry_after_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn attempts_are_bounded() {
        let mut state = RetryState::new(RetryPolicy::fixed(
            Duration::from_millis(1),
            Duration::from_millis(1),
            3,
        ));
        let error = LlmError::Http {
            status: 500,
            message: "boom".to_string(),
            retry_after_ms: None,
        };
        assert!(state.next_delay(&error).is_some());
        assert!(state.next_delay(&error).is_some());
        assert!(state.next_delay(&error).is_none());
    }
}
