use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use escape_llm::{
    ProviderQuotaTarget, QuotaCapability, fetch_provider_quota, provider_quota_capability,
};
use serde_json::{Value, json};

use crate::spawn_mock_server;

/// The verified `opencode-go` usage body: three percent-only windows.
fn opencode_go_usage_body() -> Value {
    json!({
        "usage": {
            "rolling": {
                "status": "ok",
                "percent": 0,
                "resetsAt": "2026-11-14T17:47:39.000Z"
            },
            "weekly": {
                "status": "ok",
                "percent": 79,
                "resetsAt": "2026-11-16T00:00:00.000Z"
            },
            "monthly": {
                "status": "ok",
                "percent": 46,
                "resetsAt": "2026-12-08T00:59:56.000Z"
            }
        }
    })
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn opencode_go_probe_parses_percent_windows() {
    let app = Router::new().route(
        "/zen/go/v1/usage",
        get(|| async { axum::Json(opencode_go_usage_body()) }),
    );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opencode-go".to_owned(),
            api_key: "oc_sk_test_key".to_owned(),
            management_key: None,
            // The catalog base for `opencode-go`; the probe must reduce it to
            // the origin and append its own path.
            base_url: Some(format!("{base}/inference/go/openai/v1")),
        },
    )
    .await;

    assert_eq!(result.status, "ok");
    assert!(result.error.is_none(), "{:?}", result.error);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert!(result.balances.is_empty());
    assert_eq!(result.windows.len(), 3);

    let ids: Vec<&str> = result.windows.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids, ["rolling", "weekly", "monthly"]);
    let labels: Vec<&str> = result.windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(labels, ["5-Hour Rolling", "Weekly", "Monthly"]);

    let used: Vec<Option<f64>> = result.windows.iter().map(|w| w.used_percent).collect();
    assert_eq!(used, [Some(0.0), Some(79.0), Some(46.0)]);
    let remaining: Vec<Option<f64>> = result.windows.iter().map(|w| w.remaining_percent).collect();
    assert_eq!(remaining, [Some(100.0), Some(21.0), Some(54.0)]);

    let resets: Vec<Option<i64>> = result.windows.iter().map(|w| w.reset_at_ms).collect();
    assert_eq!(
        resets,
        [
            Some(1_794_678_459_000),
            Some(1_794_787_200_000),
            Some(1_796_691_596_000),
        ]
    );
    for window in &result.windows {
        assert_eq!(window.unit, "percent");
        assert_eq!(window.limited, Some(false), "{}", window.id);
        assert_eq!(window.limit, Some(100.0));
        assert!(window.reset_label.is_none());
    }

    let json = serde_json::to_value(&result).unwrap();
    assert!(json.get("error").is_none(), "no null error field");
}

#[tokio::test]
async fn opencode_go_probe_reports_partial_on_empty_usage() {
    let app = Router::new().route(
        "/zen/go/v1/usage",
        get(|| async { axum::Json(json!({ "usage": {} })) }),
    );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opencode-go".to_owned(),
            api_key: "oc_sk_test_key".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/inference/go/openai/v1")),
        },
    )
    .await;

    assert_eq!(result.status, "partial");
    assert!(result.windows.is_empty());
    assert!(result.error.is_none());
    assert_eq!(
        result.warnings,
        vec!["OpenCode Go usage response contained no usable fields".to_owned()]
    );
}

#[tokio::test]
async fn opencode_go_probe_redacts_unauthorized_errors() {
    let app = Router::new().route(
        "/zen/go/v1/usage",
        get(|headers: HeaderMap| async move {
            // Echo the presented key back to prove the shared sanitizer strips
            // OpenCode's `oc_sk_` token format from the cached error.
            let auth = headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({
                    "type": "error",
                    "error": { "type": "AuthError", "message": "Unauthorized" },
                    "echo": auth,
                    "key": "oc_sk_live_abc123"
                })),
            )
        }),
    );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opencode-go".to_owned(),
            api_key: "oc_sk_secret_key_value".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/inference/go/openai/v1")),
        },
    )
    .await;

    assert_eq!(result.status, "error");
    assert!(result.windows.is_empty());
    let error = result.error.unwrap();
    assert!(!error.contains("oc_sk_"), "{error}");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(error.contains("/zen/go/v1/usage"), "{error}");
    let host = base.trim_start_matches("http://");
    assert!(!error.contains(host), "full URL leaked: {error}");
}

#[tokio::test]
async fn opencode_go_probe_reduces_custom_base_url_to_origin() {
    // Only the origin-relative route exists: a probe that kept the configured
    // `/whatever` path would 404 instead of returning windows.
    let app = Router::new().route(
        "/zen/go/v1/usage",
        get(|| async { axum::Json(opencode_go_usage_body()) }),
    );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opencode-go".to_owned(),
            api_key: "oc_sk_test_key".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/whatever")),
        },
    )
    .await;

    assert_eq!(result.status, "ok", "{:?}", result.error);
    assert_eq!(result.windows.len(), 3);
}

#[test]
fn opencode_go_is_live_api_while_opencode_stays_headers_only() {
    let (go, note) = provider_quota_capability("opencode-go");
    assert_eq!(go, QuotaCapability::LiveApi);
    let note = note.expect("opencode-go has a capability note");
    assert!(note.contains("OpenCode Go usage API"), "{note}");
    assert!(note.contains("rolling 5h / weekly / monthly"), "{note}");

    let (zen, note) = provider_quota_capability("opencode");
    assert_eq!(zen, QuotaCapability::RateLimitHeadersOnly);
    assert!(note.is_some());
}
