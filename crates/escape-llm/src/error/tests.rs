use serde_json::json;

use super::*;

#[test]
fn failure_kind_round_trips_and_classifies_retries() {
    for (kind, wire, retryable) in [
        (FailureKind::EmptyResponse, "empty_response", true),
        (FailureKind::Transport, "transport", true),
        (FailureKind::RateLimit, "rate_limit", true),
        (FailureKind::Quota, "quota", true),
        (FailureKind::Auth, "auth", false),
        (FailureKind::InvalidRequest, "invalid_request", false),
        (FailureKind::ModelUnavailable, "model_unavailable", false),
        (FailureKind::Unknown, "unknown", false),
    ] {
        assert_eq!(kind.as_str(), wire);
        assert_eq!(kind.is_retryable(), retryable, "{wire}");
        assert_eq!(serde_json::to_value(kind).expect("serialize"), json!(wire));
        let parsed: FailureKind = serde_json::from_value(json!(wire)).expect("deserialize");
        assert_eq!(parsed, kind);
        assert_eq!(parsed.to_string(), wire);
    }
    assert_eq!(FailureKind::default(), FailureKind::Unknown);
}

#[test]
fn failure_variant_drives_is_retryable() {
    let quota = LlmError::Failure {
        kind: FailureKind::Quota,
        message: "out of credit".to_owned(),
    };
    assert!(quota.is_retryable());
    let auth = LlmError::Failure {
        kind: FailureKind::Auth,
        message: "invalid api key".to_owned(),
    };
    assert!(!auth.is_retryable());
    assert!(auth.to_string().contains("auth"));
    assert_eq!(auth.retry_after_ms(), None);
    assert!(
        LlmError::Transport {
            message: "reset".to_owned()
        }
        .is_retryable()
    );
    assert!(
        !LlmError::InvalidRequest {
            message: "bad".to_owned()
        }
        .is_retryable()
    );
    assert!(
        LlmError::Http {
            status: 429,
            message: "Rate limit exceeded. Please try again later.".to_owned(),
            retry_after_ms: None,
        }
        .is_retryable()
    );
    assert!(
        !LlmError::Http {
            status: 429,
            message: "Quota exceeded for this account.".to_owned(),
            retry_after_ms: None,
        }
        .is_retryable()
    );
}

#[test]
fn classifier_recognizes_a_retired_model_before_its_quota_hint() {
    assert_eq!(
        classify_provider_message("Claude Opus 4.6 is no longer available."),
        FailureKind::ModelUnavailable
    );
    assert_eq!(
        classify_provider_message("The model `gpt-4-turbo` has been deprecated"),
        FailureKind::ModelUnavailable
    );
    assert_eq!(
        classify_provider_message("MODEL_NOT_FOUND: unknown model `foo`"),
        FailureKind::ModelUnavailable
    );
    assert_eq!(
        classify_provider_message("this model is not supported for this account"),
        FailureKind::ModelUnavailable
    );
}

#[test]
fn classifier_separates_quota_from_rate_limit() {
    assert_eq!(
        classify_provider_message("Resource has been exhausted (e.g. check quota)."),
        FailureKind::Quota
    );
    assert_eq!(
        classify_provider_message("insufficient_quota: billing hard limit reached"),
        FailureKind::Quota
    );
    assert_eq!(
        classify_provider_message("429 Too Many Requests: rate limit reached"),
        FailureKind::RateLimit
    );
    assert_eq!(
        classify_provider_message("provider is overloaded, try again"),
        FailureKind::RateLimit
    );
}

#[test]
fn classifier_covers_auth_and_unknown_messages() {
    assert_eq!(
        classify_provider_message("401 Unauthorized: invalid api key"),
        FailureKind::Auth
    );
    assert_eq!(
        classify_provider_message("permission denied for this key"),
        FailureKind::Auth
    );
    assert_eq!(
        classify_provider_message("maximum context length exceeded"),
        FailureKind::InvalidRequest
    );
    assert_eq!(
        classify_provider_message("invalid_request_error: Could not read request body"),
        FailureKind::InvalidRequest
    );
    assert_eq!(
        classify_provider_message("Could not read request body"),
        FailureKind::InvalidRequest
    );
    assert!(!FailureKind::InvalidRequest.is_retryable());
    assert_eq!(
        classify_provider_message("the server exploded"),
        FailureKind::Unknown
    );
}

#[test]
fn classifier_treats_an_all_accounts_cooling_message_as_quota() {
    // The exact sentence shape `escape-antigravity`'s pool emits once every
    // eligible account failed this request. The chain must advance, so this
    // has to be `Quota` and not `Unknown`.
    assert_eq!(
        classify_provider_message(
            "all Antigravity accounts are cooling down until 1763260800000 \
             (every eligible account already failed this request)"
        ),
        FailureKind::Quota
    );
    assert_eq!(
        classify_provider_message(
            "all Antigravity accounts are cooling down until 1763260800000 \
             (next reset in 4200s, exceeds the per-turn wait budget)"
        ),
        FailureKind::Quota
    );
    // A sentence with no rule still maps to `Unknown`, so the needle above
    // is the reason this classifies and not a broad catch-all.
    assert_eq!(
        classify_provider_message("the seas were angry that day"),
        FailureKind::Unknown
    );
}

#[test]
fn model_unavailable_is_never_transport_retryable() {
    let error = LlmError::Failure {
        kind: FailureKind::ModelUnavailable,
        message: "Claude Opus 4.6 is no longer available.".to_owned(),
    };
    assert!(
        !error.is_retryable(),
        "a retry cannot resurrect a retired model; the chain advances instead"
    );
    assert!(error.to_string().contains("model_unavailable"));
    assert_eq!(
        serde_json::to_value(FailureKind::ModelUnavailable).expect("serialize"),
        json!("model_unavailable")
    );
}

#[test]
fn classifier_maps_exhausted_empty_response_attempts_to_empty_response() {
    // Exact message emitted by `escape-antigravity`'s gateway after its bounded
    // retry loop, plus variants where the configured attempt count differs.
    for message in [
        "Cloud Code returned an empty response after 4 attempts",
        "Cloud Code returned an empty response after 1 attempts",
        "Cloud Code returned an empty response after 10 attempts",
    ] {
        assert_eq!(
            classify_provider_message(message),
            FailureKind::EmptyResponse,
            "{message}"
        );
    }
}

#[test]
fn classifier_maps_mid_stream_empty_output_to_empty_response() {
    let message = "upstream stream ended unexpectedly";
    assert_eq!(
        classify_provider_message(message),
        FailureKind::EmptyResponse
    );
    assert!(
        LlmError::Failure {
            kind: classify_provider_message(message),
            message: message.to_owned(),
        }
        .is_retryable()
    );
}

#[test]
fn classifier_maps_body_decode_and_stream_transport_failures_to_transport() {
    for message in [
        "stream read failed: error decoding response body",
        "STREAM READ FAILED: ERROR DECODING RESPONSE BODY: unexpected EOF",
        "stream read failed: connection reset",
        "stream read error: unexpected EOF",
        "stream transport error: broken pipe",
        "provider stream closed before completion",
        "provider stream chunk timed out",
        "stream closed before finish event",
    ] {
        let kind = classify_provider_message(message);
        assert_eq!(kind, FailureKind::Transport, "{message}");
        assert!(kind.is_retryable(), "{message}");
    }
}

#[test]
fn classifier_keeps_unrelated_provider_errors_in_their_prior_kind() {
    // Rate-limit, auth and unrelated transport prose must keep their prior
    // classes; the new needles match exact phrases only.
    assert_eq!(
        classify_provider_message("429 Too Many Requests: rate limit reached"),
        FailureKind::RateLimit
    );
    assert_eq!(
        classify_provider_message("401 Unauthorized: invalid api key"),
        FailureKind::Auth
    );
    assert_eq!(
        classify_provider_message("connection reset by peer"),
        FailureKind::Unknown
    );
    assert_eq!(
        classify_provider_message("cloud code returned a non-empty response"),
        FailureKind::Unknown
    );
}

#[test]
fn google_error_details_extracts_retry_info_and_terminal_quota_failure() {
    let retry_body = serde_json::json!({
        "error": {
            "code": 429,
            "message": "Resource exhausted",
            "details": [
                { "@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "49s" }
            ]
        }
    })
    .to_string();
    let parsed = parse_google_error_details(&retry_body);
    assert_eq!(parsed.retry_after_ms, Some(49_000));
    assert!(!parsed.terminal_quota);

    let quota_body = serde_json::json!({
        "error": {
            "code": 429,
            "message": "Quota limit 0",
            "details": [
                {
                    "@type": "type.googleapis.com/google.rpc.QuotaFailure",
                    "violations": [{
                        "quotaMetric": "generativelanguage.googleapis.com/generate_content_free_tier_requests",
                        "quotaValue": "0",
                        "description": "enforced_spend_limit_reached (limit: 0)"
                    }]
                }
            ]
        }
    })
    .to_string();
    let parsed_quota = parse_google_error_details(&quota_body);
    assert!(parsed_quota.terminal_quota);
    assert!(!parsed_quota.violations.is_empty());

    let policy_err = LlmError::PolicyBlocked {
        message: "PROHIBITED_CONTENT".to_owned(),
    };
    assert!(!policy_err.is_retryable());
    assert!(
        !LlmError::QuotaTerminal {
            message: "limit 0".to_owned()
        }
        .is_retryable()
    );
    assert_eq!(
        classify_provider_message("policy_blocked: prompt blocked by Gemini (PROHIBITED_CONTENT)"),
        FailureKind::PolicyBlocked
    );
    assert!(!FailureKind::PolicyBlocked.is_retryable());
    assert!(
        !LlmError::Http {
            status: 402,
            message: "Payment Required".to_owned(),
            retry_after_ms: None,
        }
        .is_retryable()
    );
}

#[test]
fn all_cooling_formats_without_double_prefix_and_routed_stream_is_transport() {
    let cooling = LlmError::AllCooling {
        provider: "malibu".to_owned(),
        kind: FailureKind::Quota,
        retry_after_ms: 277_000,
    };
    let text = cooling.to_string();
    assert!(
        !text.contains("provider failure (quota): provider failure"),
        "{text}"
    );
    assert!(text.contains("malibu") && text.contains("277s"), "{text}");
    assert_eq!(cooling.retry_after_ms(), Some(277_000));
    assert!(!cooling.is_retryable());

    assert_eq!(
        classify_provider_message("api_error: Routed stream failed"),
        FailureKind::Transport
    );
    assert_eq!(
        classify_provider_message("400 api_error: malformed tool schema"),
        FailureKind::Unknown
    );
}

#[test]
fn url_redaction_strips_userinfo_query_and_fragment_without_corrupting_prose() {
    assert_eq!(
        redact_url(
            "https://user:p@ss@generativelanguage.googleapis.com/v1beta/models?key=AIzaSecret#frag"
        ),
        "https://generativelanguage.googleapis.com/v1beta/models"
    );
    assert_eq!(
        redact_url("https://user:pass@[::1]:8443/v1/chat?token=abc"),
        "https://[::1]:8443/v1/chat"
    );
    let err_msg = "error sending request for url (https://bot:secret@api.example.com/v1/stream?key=AIza123#top), retrying later; contact ops@example.com";
    let redacted = redact_urls(err_msg);
    assert!(!redacted.contains("secret"), "{redacted}");
    assert!(!redacted.contains("AIza123"), "{redacted}");
    assert!(!redacted.contains("#top"), "{redacted}");
    assert!(
        redacted.contains("(https://api.example.com/v1/stream), retrying later"),
        "{redacted}"
    );
    assert!(redacted.contains("ops@example.com"), "{redacted}");
    assert_eq!(
        redact_urls("plain error without urls"),
        "plain error without urls"
    );
}

#[test]
fn permanent_thinking_markers_are_never_retryable_even_on_5xx_or_409() {
    for message in [
        "thinking blocks in the latest assistant message cannot be modified",
        "Thinking blocks must remain as they were in the original response.",
        "Reasoning is mandatory for this endpoint and cannot be disabled.",
        "thinking.type.disabled is not supported for this model",
        "Invalid signature in thinking block",
        "encrypted_content could not be decrypted",
    ] {
        assert!(is_permanent_thinking_error(message), "{message}");
        assert_eq!(
            classify_provider_message(message),
            FailureKind::InvalidRequest,
            "{message}"
        );
        for status in [400, 409, 422, 429, 500] {
            let err = LlmError::Http {
                status,
                message: message.to_owned(),
                retry_after_ms: None,
            };
            assert!(!err.is_retryable(), "status={status} msg={message}");
        }
        let failure = LlmError::Failure {
            kind: FailureKind::Transport,
            message: message.to_owned(),
        };
        assert!(!failure.is_retryable(), "{message}");
    }
}
