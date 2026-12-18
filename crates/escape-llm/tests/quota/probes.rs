use axum::Router;
use axum::routing::get;
use escape_llm::{
    ProviderQuotaTarget, QuotaCapability, fetch_provider_quota, provider_quota_capability,
};
use serde_json::{Value, json};

use crate::spawn_mock_server;

#[allow(clippy::too_many_lines)]
fn mock_quota_router() -> Router {
    Router::new()
        .route(
            "/openrouter/api/v1/key",
            get(|| async {
                axum::Json(json!({
                    "data": {
                        "label": "sk-or-v1-dev",
                        "usage": 2.5,
                        "usage_daily": 0.4,
                        "usage_weekly": 1.5,
                        "usage_monthly": 2.5,
                        "limit": 10.0,
                        "limit_remaining": 7.5,
                        "limit_reset": "monthly",
                        "is_free_tier": false,
                        "rate_limit": { "requests": 20, "interval": "10s" }
                    }
                }))
            }),
        )
        .route(
            "/openrouter/api/v1/credits",
            get(|| async {
                axum::Json(json!({
                    "data": {
                        "total_credits": 50.0,
                        "total_usage": 12.5
                    }
                }))
            }),
        )
        .route(
            "/deepseek/user/balance",
            get(|| async {
                axum::Json(json!({
                    "is_available": true,
                    "balance_infos": [
                        {
                            "currency": "USD",
                            "total_balance": "14.25",
                            "granted_balance": "4.25",
                            "topped_up_balance": "10.00"
                        }
                    ]
                }))
            }),
        )
        .route(
            "/moonshot/v1/users/me/balance",
            get(|| async {
                axum::Json(json!({
                    "data": {
                        "available_balance": 32.5,
                        "cash_balance": 20.0,
                        "voucher_balance": 12.5
                    }
                }))
            }),
        )
        .route(
            "/siliconflow/v1/user/info",
            get(|| async {
                axum::Json(json!({
                    "data": {
                        "name": "sf-user",
                        "status": "normal",
                        "balance": "8.5",
                        "chargeBalance": "5.0",
                        "totalBalance": "13.5"
                    }
                }))
            }),
        )
        .route(
            "/api/monitor/usage/quota/limit",
            get(|| async {
                axum::Json(json!({
                    "code": 200,
                    "success": true,
                    "data": {
                        "limits": [
                            {
                                "type": "TOKENS_LIMIT",
                                "unit": 3,
                                "number": 5,
                                "usage": 40_000_000,
                                "currentValue": 10_000_000,
                                "remaining": 30_000_000,
                                "percentage": 25,
                                "nextResetTime": 1_794_618_000_000_i64
                            }
                        ]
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
                        "current_interval_total_count": 5_000_000,
                        "current_interval_usage_count": 3_500_000,
                        "current_interval_reset_time": "2026-11-14T03:00:00Z"
                    }
                }))
            }),
        )
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn probes_live_provider_quotas_and_balances_cleanly() {
    let base = spawn_mock_server(mock_quota_router()).await;
    let http = reqwest::Client::new();

    // OpenRouter with management key
    let or = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "openrouter".to_owned(),
            api_key: "sk-or-test".to_owned(),
            management_key: Some("sk-or-mgmt".to_owned()),
            base_url: Some(format!("{base}/openrouter/api/v1")),
        },
    )
    .await;
    assert_eq!(or.status, "ok");
    assert_eq!(or.key_label.as_deref(), Some("sk-or-v1-dev"));
    assert_eq!(or.rate_limit_rule.as_deref(), Some("20 req / 10s"));
    assert_eq!(or.windows.len(), 2);
    assert_eq!(or.windows[0].id, "account_credits");
    assert_eq!(or.windows[0].remaining, Some(37.5));
    assert_eq!(or.windows[1].id, "key_limit");
    assert_eq!(or.windows[1].remaining, Some(7.5));
    let or_json: Value = serde_json::to_value(&or).unwrap();
    assert!(or_json.get("error").is_none(), "no null error field");

    // DeepSeek
    let ds = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "deepseek".to_owned(),
            api_key: "sk-ds".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/deepseek")),
        },
    )
    .await;
    assert_eq!(ds.status, "ok");
    assert_eq!(ds.balances.len(), 1);
    assert_eq!(ds.balances[0].remaining, Some(14.25));
    assert_eq!(ds.balances[0].currency, "USD");

    // Moonshot
    let ms = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "moonshotai".to_owned(),
            api_key: "sk-ms".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/moonshot/v1")),
        },
    )
    .await;
    assert_eq!(ms.status, "ok");
    assert_eq!(ms.balances[0].remaining, Some(32.5));

    // SiliconFlow
    let sf = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "siliconflow".to_owned(),
            api_key: "sk-sf".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/siliconflow/v1")),
        },
    )
    .await;
    assert_eq!(sf.status, "ok");
    assert_eq!(sf.balances[0].remaining, Some(13.5));

    // Z.AI Coding Plan
    let zai = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "zai-coding-plan".to_owned(),
            api_key: "sk-zai".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/api/coding/paas/v4")),
        },
    )
    .await;
    assert_eq!(zai.status, "ok");
    assert_eq!(zai.windows.len(), 1);
    assert_eq!(zai.windows[0].label, "5-Hour Token Quota");
    assert_eq!(zai.windows[0].used_percent, Some(25.0));
    assert_eq!(zai.windows[0].remaining_percent, Some(75.0));

    // MiniMax Token Plan
    let mm = fetch_provider_quota(
        &http,
        &ProviderQuotaTarget {
            provider_id: "minimax-coding-plan".to_owned(),
            api_key: "sk-mm".to_owned(),
            management_key: None,
            base_url: Some(format!("{base}/anthropic/v1")),
        },
    )
    .await;
    assert_eq!(mm.status, "ok");
    assert_eq!(mm.windows.len(), 1);
    assert_eq!(mm.windows[0].remaining, Some(3_500_000.0));
    assert_eq!(mm.windows[0].used_percent, Some(30.0));

    // OpenCode Go is now a live-API provider; the probe itself is covered by
    // the dedicated `opencode_go_*` tests below.
    let (cap, note) = provider_quota_capability("opencode-go");
    assert_eq!(cap, QuotaCapability::LiveApi);
    assert!(note.is_some());
}

#[test]
fn capability_table_matches_real_provider_ids() {
    let (google, note) = provider_quota_capability("google");
    assert_eq!(google, QuotaCapability::RateLimitHeadersOnly);
    assert!(note.is_some_and(|text| text.contains("rate-limit headers")));

    // `google-antigravity` is not a provider id; only `google` exists and its
    // Antigravity quota is aggregated by escape-server, so the probe table must not
    // claim a live quota API for the phantom id.
    let (phantom, _) = provider_quota_capability("google-antigravity");
    assert_eq!(phantom, QuotaCapability::RateLimitHeadersOnly);

    let (deepseek, note) = provider_quota_capability("deepseek");
    assert_eq!(deepseek, QuotaCapability::LiveApi);
    assert!(note.is_none());

    let (nous, note) = provider_quota_capability("nous");
    assert_eq!(nous, QuotaCapability::RateLimitHeadersOnly);
    assert!(note.is_some_and(|text| text.contains("portal.nousresearch.com")));
}
