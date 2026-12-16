use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use serde_json::json;
use tokio::net::TcpListener;

#[derive(Clone, Default)]
pub(crate) struct MockProviderCounters {
    pub(crate) openrouter_key: Arc<AtomicUsize>,
    pub(crate) openrouter_credits: Arc<AtomicUsize>,
    pub(crate) deepseek_balance: Arc<AtomicUsize>,
    pub(crate) ag_quota: Arc<AtomicUsize>,
    pub(crate) opencode_go_usage: Arc<AtomicUsize>,
}

pub(crate) struct MockServer {
    pub(crate) base_url: String,
    pub(crate) counters: MockProviderCounters,
}

pub(crate) fn mock_openrouter_routes(counters: MockProviderCounters) -> Router {
    let key_ctr = counters.openrouter_key;
    let cred_ctr = counters.openrouter_credits;
    Router::new()
        .route(
            "/api/v1/key",
            get(move |headers: HeaderMap| {
                let ctr = Arc::clone(&key_ctr);
                async move {
                    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())
                        != Some("Bearer sk-or-test-123")
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": {"message": "bad key"}})),
                        );
                    }
                    ctr.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "data": {
                                "label": "openrouter-prod",
                                "limit": 100.0,
                                "limit_remaining": 62.5,
                                "usage": 37.5,
                                "usage_daily": 1.5,
                                "usage_weekly": 8.0,
                                "usage_monthly": 24.0,
                                "is_free_tier": false,
                                "rate_limit": { "requests": 200, "interval": "10s" }
                            }
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/v1/credits",
            get(move |headers: HeaderMap| {
                let ctr = Arc::clone(&cred_ctr);
                async move {
                    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())
                        != Some("Bearer sk-or-mgmt-secret")
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": {"message": "bad management key"}})),
                        );
                    }
                    ctr.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "data": { "total_credits": 250.0, "total_usage": 80.0 }
                        })),
                    )
                }
            }),
        )
}

pub(crate) fn mock_deepseek_and_ag_routes(counters: MockProviderCounters) -> Router {
    let ds_ctr = counters.deepseek_balance;
    let ag_ctr = counters.ag_quota;
    Router::new()
        .route(
            "/user/balance",
            get(move |headers: HeaderMap| {
                let ctr = Arc::clone(&ds_ctr);
                async move {
                    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())
                        != Some("Bearer sk-ds-test-456")
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": "bad deepseek key"})),
                        );
                    }
                    ctr.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "is_available": true,
                            "balance_infos": [{
                                "currency": "USD",
                                "total_balance": "19.50",
                                "granted_balance": "2.00",
                                "topped_up_balance": "17.50"
                            }]
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1internal:fetchAvailableModels",
            post(|| async {
                axum::Json(json!({
                    "models": {
                        "claude-sonnet-4-6": {
                            "displayName": "Claude Sonnet 4.6",
                            "quotaInfo": {
                                "remainingFraction": 0.90,
                                "resetTime": "2030-01-01T00:00:00Z"
                            }
                        }
                    }
                }))
            }),
        )
        .route(
            "/v1internal:retrieveUserQuota",
            post(move || {
                let ctr = Arc::clone(&ag_ctr);
                async move {
                    ctr.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({
                        "buckets": [{
                            "modelId": "gemini-2.5-pro",
                            "remainingFraction": 0.72,
                            "resetTime": "2030-01-01T00:00:00Z"
                        }]
                    }))
                }
            }),
        )
        .route("/version", get(|| async { "1.0.0\n" }))
}

/// Live `GET /zen/go/v1/usage` probe: percent windows with `resetsAt`.
///
/// The response shape is the one the real endpoint returns:
/// `{"usage":{"rolling":{"status":"ok","percent":0,"resetsAt":"…"},…}}`.
pub(crate) fn mock_opencode_go_routes(counters: MockProviderCounters) -> Router {
    let usage_ctr = counters.opencode_go_usage;
    Router::new().route(
        "/zen/go/v1/usage",
        get(move |headers: HeaderMap| {
            let ctr = Arc::clone(&usage_ctr);
            async move {
                let auth = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok());
                let (rolling, weekly, monthly) = match auth {
                    Some("Bearer oc-go-test-key") => (0, 79, 46),
                    Some("Bearer oc-go-test-key-2") => (35, 12, 8),
                    _ => {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({
                                "type": "error",
                                "error": {"type": "AuthError", "message": "Unauthorized"}
                            })),
                        );
                    }
                };
                ctr.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "usage": {
                            "rolling": {
                                "status": "ok",
                                "percent": rolling,
                                "resetsAt": "2026-11-14T17:47:39.000Z"
                            },
                            "weekly": {
                                "status": "ok",
                                "percent": weekly,
                                "resetsAt": "2026-11-16T00:00:00.000Z"
                            },
                            "monthly": {
                                "status": "ok",
                                "percent": monthly,
                                "resetsAt": "2026-12-08T00:59:56.000Z"
                            }
                        }
                    })),
                )
            }
        }),
    )
}

pub(crate) async fn start_mock_upstream() -> MockServer {
    let counters = MockProviderCounters::default();
    let app = mock_openrouter_routes(counters.clone())
        .merge(mock_deepseek_and_ag_routes(counters.clone()))
        .merge(mock_opencode_go_routes(counters.clone()));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    MockServer {
        base_url: format!("http://{addr}"),
        counters,
    }
}
