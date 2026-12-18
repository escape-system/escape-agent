use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use escape_llm::{ProviderQuotaTarget, QuotaCapability, fetch_provider_quota};
use serde_json::json;

use crate::spawn_mock_server;

#[tokio::test]
async fn numeric_reset_times_render_as_epoch_millis_not_1970() {
    let app = Router::new()
        .route(
            "/api/monitor/usage/quota/limit",
            get(|| async {
                axum::Json(json!({
                    "success": true,
                    "data": {
                        "limits": [{
                            "type": "TOKENS_LIMIT",
                            "unit": 3,
                            "number": 5,
                            "usage": 100.0,
                            "currentValue": 10.0,
                            "remaining": 90.0,
                            "percentage": 10
                            ,"nextResetTime": 1_794_618_000_i64
                        }]
                    }
                }))
            }),
        )
        .route(
            "/v1/token_plan/remains",
            get(|| async {
                axum::Json(json!({
                    "base_resp": { "status_code": 0, "status_msg": "success" },
                    "data": {
                        "current_interval_total_count": 100,
                        "current_interval_usage_count": 40,
                        "current_interval_reset_time": 1_794_618_000_i64
                    }
                }))
            }),
        );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let zai = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "zai".to_owned(),
            api_key: "sk-zai".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/gateway")),
        },
    )
    .await;
    assert_eq!(zai.status, "ok");
    assert_eq!(zai.windows[0].reset_at_ms, Some(1_794_618_000_000));

    let mm = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "minimax".to_owned(),
            api_key: "sk-mm".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/gateway")),
        },
    )
    .await;
    assert_eq!(mm.status, "ok");
    assert_eq!(mm.windows[0].reset_at_ms, Some(1_794_618_000_000));
}

#[tokio::test]
async fn unusable_probe_bodies_report_partial_without_inventing_values() {
    let app = Router::new()
        .route(
            "/empty/user/balance",
            get(|| async { axum::Json(json!({ "unexpected": true })) }),
        )
        .route(
            "/empty/users/me/balance",
            get(|| async { axum::Json(json!({ "data": {} })) }),
        )
        .route(
            "/empty/user/info",
            get(|| async { axum::Json(json!({ "unexpected": true })) }),
        );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let cases = [
        ("deepseek", "DeepSeek"),
        ("moonshotai", "Moonshot"),
        ("siliconflow", "SiliconFlow"),
    ];
    for (provider_id, provider_name) in cases {
        let result = fetch_provider_quota(
            &http,
            &ProviderQuotaTarget {
                provider_id: provider_id.to_owned(),
                api_key: "sk-test".to_owned(),
                management_key: None,
                base_url: Some(format!("{base}/empty")),
            },
        )
        .await;
        assert_eq!(result.status, "partial", "{provider_id}");
        assert!(result.windows.is_empty(), "{provider_id}");
        assert!(result.balances.is_empty(), "{provider_id}");
        assert!(result.error.is_none(), "{provider_id}");
        assert_eq!(result.warnings.len(), 1, "{provider_id}");
        assert_eq!(
            result.warnings[0],
            format!("{provider_name} quota response contained no usable fields"),
            "{provider_id}"
        );
    }
}

#[tokio::test]
async fn plan_probes_report_partial_on_bodies_without_windows() {
    let app = Router::new()
        .route(
            "/api/monitor/usage/quota/limit",
            get(|| async { axum::Json(json!({ "success": true, "data": {} })) }),
        )
        .route(
            "/v1/token_plan/remains",
            get(|| async { axum::Json(json!({ "base_resp": { "status_code": 0 } })) }),
        )
        .route(
            "/empty-or/key",
            get(|| async { axum::Json(json!({ "data": { "label": "no-quota" } })) }),
        );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    // Z.AI, MiniMax, and OpenRouter share the origin-based target shape below;
    // each must report `partial` rather than a fabricated `ok`.
    let cases = [
        ("zai", "Z.AI", format!("{base}/gateway")),
        ("minimax", "MiniMax", format!("{base}/gateway")),
        ("openrouter", "OpenRouter", format!("{base}/empty-or")),
    ];
    for (provider_id, provider_name, base_url) in cases {
        let result = fetch_provider_quota(
            &http,
            &ProviderQuotaTarget {
                provider_id: provider_id.to_owned(),
                api_key: "sk-test".to_owned(),
                management_key: None,
                base_url: Some(base_url),
            },
        )
        .await;
        assert_eq!(result.status, "partial", "{provider_id}");
        assert!(result.windows.is_empty(), "{provider_id}");
        assert!(result.error.is_none(), "{provider_id}");
        assert_eq!(
            result.warnings,
            vec![format!(
                "{provider_name} quota response contained no usable fields"
            )],
            "{provider_id}"
        );
    }
}

#[tokio::test]
async fn probe_errors_redact_secrets_and_name_only_the_endpoint_path() {
    let app = Router::new().route(
        "/leak/user/balance",
        get(|| async {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"error":"invalid key sk-or-secret-abc123","hint":"Bearer leaked.token"}"#,
            )
        }),
    );
    let base = spawn_mock_server(app).await;
    let http = reqwest::Client::new();

    let result = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "deepseek".to_owned(),
            api_key: "sk-test".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/leak")),
        },
    )
    .await;

    assert_eq!(result.status, "error");
    let error = result.error.unwrap();
    assert!(!error.contains("sk-or-secret"), "{error}");
    assert!(!error.contains("leaked.token"), "{error}");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(error.contains("/leak/user/balance"), "{error}");
    let host = base.trim_start_matches("http://");
    assert!(!error.contains(host), "full URL leaked: {error}");
}

#[test]
fn quota_facade_keeps_public_module_paths() {
    // `escape-server` imports these through the `escape_llm::quota::{...}` module path.
    let _client: reqwest::Client = escape_llm::quota::default_http_client();
    assert!(escape_llm::quota::now_epoch_ms() > 1_600_000_000_000);
    let _: fn(&str) -> (QuotaCapability, Option<&'static str>) =
        escape_llm::quota::provider_quota_capability;
    let _: fn(&str, i64) -> Option<i64> = escape_llm::quota::parse_reset_timestamp;
    let _: fn(&str) -> Option<i64> = escape_llm::quota::parse_rfc3339_ms;
    let window = escape_llm::quota::QuotaWindow {
        id: "w".to_owned(),
        label: "W".to_owned(),
        unit: "USD".to_owned(),
        limit: None,
        used: None,
        remaining: None,
        used_percent: None,
        remaining_percent: None,
        limited: None,
        reset_at_ms: None,
        reset_label: None,
    };
    let json = serde_json::to_value(&window).unwrap();
    assert!(json.get("limit").is_none(), "optional fields are omitted");
}
