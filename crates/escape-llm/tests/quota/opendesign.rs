use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::header::COOKIE;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use escape_llm::{
    ProviderQuotaTarget, QuotaCapability, fetch_provider_quota, provider_quota_capability,
};
use serde_json::{Value, json};

use crate::spawn_mock_server;

fn opendesign_usage_body(rem_5h: &str, used_5h: &str, tier: &str) -> Value {
    json!({
        "workspaceId": "ws_abc123",
        "generatedAt": "2026-12-21T00:00:00.000Z",
        "eligible": true,
        "tier": tier,
        "windows": [
            {
                "policyId": "pol_5h",
                "durationSeconds": 18000,
                "resetMode": "anchored_recurring",
                "usedCredits": used_5h,
                "limitCredits": "50000",
                "remainingCredits": rem_5h,
                "windowStart": "2026-12-20T21:00:00.000Z",
                "resetsAt": "2026-12-21T02:00:00.000Z"
            },
            {
                "policyId": "pol_7d",
                "durationSeconds": 604_800,
                "resetMode": "anchored_recurring",
                "usedCredits": "10451",
                "limitCredits": "150000",
                "remainingCredits": "139549",
                "windowStart": "2026-12-15T00:00:00.000Z",
                "resetsAt": "2026-12-22T00:00:00.000Z"
            }
        ]
    })
}

fn opendesign_router(rem_5h: &'static str, used_5h: &'static str, tier: &'static str) -> Router {
    Router::new()
        .route(
            "/api/v1/workspaces/current",
            get(move |headers: HeaderMap| async move {
                let cookie = headers.get(COOKIE).and_then(|v| v.to_str().ok());
                if cookie != Some("__Secure-better-auth.session_token=od_sess_secret_42") {
                    return (
                        StatusCode::UNAUTHORIZED,
                        axum::Json(json!({ "error": "invalid cookie", "cookie": cookie })),
                    );
                }
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "userId": "usr_1",
                        "workspaceId": "ws_abc123",
                        "workspaceName": "Personal",
                        "workspaceType": "personal",
                        "personalMembershipTier": tier
                    })),
                )
            }),
        )
        .route(
            "/api/v1/workspaces/ws_abc123/billing/coding-plan-usage",
            get(move |headers: HeaderMap| async move {
                let cookie = headers.get(COOKIE).and_then(|v| v.to_str().ok());
                let ws = headers
                    .get("x-vela-workspace-id")
                    .and_then(|v| v.to_str().ok());
                if cookie != Some("__Secure-better-auth.session_token=od_sess_secret_42")
                    || ws != Some("ws_abc123")
                {
                    return (
                        StatusCode::FORBIDDEN,
                        axum::Json(json!({ "error": "missing header" })),
                    );
                }
                (
                    StatusCode::OK,
                    axum::Json(opendesign_usage_body(rem_5h, used_5h, tier)),
                )
            }),
        )
}

#[tokio::test]
async fn opendesign_probe_parses_5h_and_7d_windows_with_cookie_and_workspace_headers() {
    let base = spawn_mock_server(opendesign_router("49500", "500", "go")).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opendesign".to_owned(),
            api_key: "od_api_unused".to_owned(),
            // Verify pasted full Cookie header format is normalized cleanly.
            management_key: Some(
                "Cookie: __Secure-better-auth.session_token=od_sess_secret_42; Path=/".to_owned(),
            ),
            base_url: Some(format!("{base}/v1")),
        },
    )
    .await;

    assert_eq!(result.status, "ok", "{result:?}");
    assert!(result.error.is_none());
    assert!(result.warnings.is_empty());
    assert_eq!(result.key_label.as_deref(), Some("Personal (go)"));
    assert_eq!(
        result.rate_limit_rule.as_deref(),
        Some("10 concurrent slots")
    );
    assert_eq!(result.windows.len(), 2);

    let five_h = &result.windows[0];
    assert_eq!(five_h.id, "rolling_5h");
    assert_eq!(five_h.label, "5-Hour Coding Plan");
    assert_eq!(five_h.unit, "credits");
    assert_eq!(five_h.used, Some(500.0));
    assert_eq!(five_h.limit, Some(50_000.0));
    assert_eq!(five_h.remaining, Some(49_500.0));
    assert_eq!(five_h.used_percent, Some(1.0));
    assert_eq!(five_h.remaining_percent, Some(99.0));
    assert_eq!(five_h.limited, Some(false));
    assert_eq!(five_h.reset_at_ms, Some(1_797_818_400_000));

    let seven_d = &result.windows[1];
    assert_eq!(seven_d.id, "weekly_7d");
    assert_eq!(seven_d.label, "7-Day Coding Plan");
    assert_eq!(seven_d.used, Some(10_451.0));
    assert_eq!(seven_d.limit, Some(150_000.0));
    assert_eq!(seven_d.remaining, Some(139_549.0));
    assert_eq!(seven_d.limited, Some(false));
    assert_eq!(seven_d.reset_at_ms, Some(1_797_897_600_000));
}

#[tokio::test]
async fn opendesign_probe_warns_when_coding_plan_is_exhausted() {
    let base = spawn_mock_server(opendesign_router("0", "50000", "go_plus")).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opendesign".to_owned(),
            api_key: String::new(),
            management_key: Some("od_sess_secret_42".to_owned()),
            base_url: Some(format!("{base}/v1")),
        },
    )
    .await;

    assert_eq!(result.status, "partial");
    assert_eq!(
        result.rate_limit_rule.as_deref(),
        Some("20 concurrent slots")
    );
    assert_eq!(result.windows[0].limited, Some(true));
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("API wallet balance")),
        "{:?}",
        result.warnings
    );
}

#[tokio::test]
async fn opendesign_probe_requires_session_cookie_without_calling_upstream() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let app = Router::new().route(
        "/api/v1/workspaces/current",
        get(move || {
            let seen = Arc::clone(&seen);
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                StatusCode::UNAUTHORIZED
            }
        }),
    );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opendesign".to_owned(),
            api_key: "od_api_key_only".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/v1")),
        },
    )
    .await;

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(result.status, "partial");
    assert!(result.windows.is_empty());
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("__Secure-better-auth.session_token"))
    );
}

#[tokio::test]
async fn opendesign_probe_redacts_session_token_and_host_on_unauthorized() {
    let base = spawn_mock_server(opendesign_router("49500", "500", "go")).await;
    let http = reqwest::Client::new();
    let bad_token = "raw_unprefixed_session_token_999";

    let app = Router::new().route(
        "/api/v1/workspaces/current",
        get(|headers: HeaderMap| async move {
            let cookie = headers
                .get(COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({
                    "error": "unauthorized",
                    "echo_raw": "raw_unprefixed_session_token_999",
                    "echo_cookie": cookie
                })),
            )
        }),
    );
    let echo_base = spawn_mock_server(app).await;
    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opendesign".to_owned(),
            api_key: String::new(),
            management_key: Some(bad_token.to_owned()),
            base_url: Some(echo_base.clone()),
        },
    )
    .await;

    assert_eq!(result.status, "error");
    let error = result.error.unwrap();
    assert!(!error.contains(bad_token), "{error}");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(error.contains("/api/v1/workspaces/current"), "{error}");
    let host = echo_base.trim_start_matches("http://");
    assert!(!error.contains(host), "{error}");
    let _ = base;
}

#[tokio::test]
async fn opendesign_probe_reports_partial_when_workspace_ineligible() {
    let app = Router::new()
        .route(
            "/api/v1/workspaces/current",
            get(|| async {
                axum::Json(json!({ "workspaceId": "ws_free", "workspaceName": "Free" }))
            }),
        )
        .route(
            "/api/v1/workspaces/ws_free/billing/coding-plan-usage",
            get(|| async { axum::Json(json!({ "eligible": false, "windows": [] })) }),
        );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "opendesign".to_owned(),
            api_key: String::new(),
            management_key: Some("tok_ok".to_owned()),
            base_url: Some(base),
        },
    )
    .await;

    assert_eq!(result.status, "partial");
    assert!(result.windows.is_empty());
    assert!(
        result.warnings.iter().any(|w| w.contains("not eligible")),
        "{:?}",
        result.warnings
    );
}

#[test]
fn opendesign_declares_live_api_capability_with_honest_note() {
    let (cap, note) = provider_quota_capability("opendesign");
    assert_eq!(cap, QuotaCapability::LiveApi);
    let note = note.expect("note");
    assert!(
        note.contains("__Secure-better-auth.session_token"),
        "{note}"
    );
    assert!(note.contains("amr-api.open-design.ai"), "{note}");
    assert_eq!(
        provider_quota_capability("open-design").0,
        QuotaCapability::LiveApi
    );
}
