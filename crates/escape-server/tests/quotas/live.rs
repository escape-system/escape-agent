use std::sync::atomic::Ordering;

use axum::Router;
use axum::http::{Method, StatusCode};
use escape_antigravity::ANTIGRAVITY_PROVIDER_ID;
use escape_server::router;
use serde_json::{Value, json};

use crate::harness::setup_harness;
use crate::mocks::MockProviderCounters;
use crate::support::{assert_no_nulls, call, find_provider};

pub(crate) async fn verify_openrouter_management_flow(
    app: &Router,
    counters: &MockProviderCounters,
) {
    let (status, _) = call(
        app,
        Method::PUT,
        "/api/quotas/openrouter/management-key",
        Some(json!({ "key": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, put_resp) = call(
        app,
        Method::PUT,
        "/api/quotas/openrouter/management-key",
        Some(json!({ "key": "sk-or-mgmt-secret" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{put_resp:?}");
    assert_eq!(put_resp.unwrap()["data"]["configured"], true);

    // A PUT invalidates the cached `openrouter` entry, and `GET /api/quotas` is
    // cache-first: the blocking refresh is what re-probes with the new key.
    let (status, after_mgmt) = call(app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK);
    let after_mgmt = after_mgmt.unwrap();
    assert_no_nulls(&after_mgmt, "$");
    assert!(!after_mgmt.to_string().contains("sk-or-mgmt-secret"));
    assert_eq!(counters.openrouter_credits.load(Ordering::SeqCst), 1);

    let or_with_credits = find_provider(&after_mgmt, "openrouter");
    assert_eq!(or_with_credits["hasManagementKey"], true);
    assert!(
        or_with_credits["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "account_credits" && w["remaining"] == 170.0),
        "expected account_credits window in {or_with_credits:?}"
    );

    let (status, integrations) = call(app, Method::GET, "/api/integration", None).await;
    assert_eq!(status, StatusCode::OK);
    let int_rows = integrations.unwrap()["data"].as_array().unwrap().clone();
    assert!(
        int_rows
            .iter()
            .all(|row| row["id"] != "openrouter-management")
    );

    let (status, _) = call(
        app,
        Method::DELETE,
        "/api/quotas/openrouter/management-key",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, cleared) = call(app, Method::GET, "/api/quotas", None).await;
    assert_eq!(status, StatusCode::OK);
    let cleared = cleared.unwrap();
    let cleared_or = find_provider(&cleared, "openrouter");
    assert_eq!(cleared_or["hasManagementKey"], false);
}

#[tokio::test]
async fn quotas_probes_live_apis_caches_and_manages_openrouter_key() {
    let harness = setup_harness().await;
    let app = router(harness.state.clone());

    let (status, refreshed) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{refreshed:?}");
    let refreshed = refreshed.unwrap();
    assert_no_nulls(&refreshed, "$");
    assert!(!refreshed.to_string().contains("sk-or-test-123"));
    assert!(!refreshed.to_string().contains("sk-ds-test-456"));

    assert_eq!(
        harness
            .upstream
            .counters
            .openrouter_key
            .load(Ordering::SeqCst),
        1
    );
    assert_eq!(
        harness
            .upstream
            .counters
            .openrouter_credits
            .load(Ordering::SeqCst),
        0
    );
    assert_eq!(
        harness
            .upstream
            .counters
            .deepseek_balance
            .load(Ordering::SeqCst),
        1
    );
    assert!(harness.upstream.counters.ag_quota.load(Ordering::SeqCst) >= 1);

    // openrouter, deepseek, opencode-go (live usage API) and google/Antigravity
    // all report windows/balances; the env-only provider is headers-only.
    assert_eq!(refreshed["data"]["summary"]["liveQuotaCount"], 4);
    let providers = refreshed["data"]["providers"].as_array().unwrap();
    let ids: Vec<&str> = providers
        .iter()
        .filter_map(|p| p["providerID"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["deepseek", "google", "opencode-go", "openrouter", "envonly"],
        "only active/config/env-backed providers may appear, ranked by capability: {providers:?}"
    );
    assert_eq!(refreshed["data"]["summary"]["providerCount"], ids.len());
    assert_eq!(
        harness
            .upstream
            .counters
            .opencode_go_usage
            .load(Ordering::SeqCst),
        1,
        "opencode-go must be probed once per force refresh"
    );
    assert_eq!(
        providers
            .iter()
            .filter(|p| p["providerID"] == ANTIGRAVITY_PROVIDER_ID)
            .count(),
        1,
        "Antigravity/Google must appear once without duplicate cards: {providers:?}"
    );

    assert_live_provider_cards(&refreshed);

    // Subsequent GET hits the 60s TTL cache.
    let (status, cached_resp) = call(&app, Method::GET, "/api/quotas", None).await;
    assert_eq!(status, StatusCode::OK);
    let cached_resp = cached_resp.unwrap();
    assert_no_nulls(&cached_resp, "$");
    assert_eq!(find_provider(&cached_resp, "openrouter")["cached"], true);
    assert_eq!(
        harness
            .upstream
            .counters
            .openrouter_key
            .load(Ordering::SeqCst),
        1
    );
    assert_eq!(
        harness
            .upstream
            .counters
            .deepseek_balance
            .load(Ordering::SeqCst),
        1
    );

    verify_openrouter_management_flow(&app, &harness.upstream.counters).await;
}

/// `GET /api/quotas` is cache-first: a cold cache answers immediately with an
/// unprobed snapshot plus `refreshing: true`, exactly one background probe pass
/// follows, and a second GET inside the TTL re-probes nothing.
#[tokio::test]
async fn quotas_get_is_cache_first_and_refreshes_in_the_background() {
    let harness = setup_harness().await;
    let app = router(harness.state.clone());
    let counters = harness.upstream.counters.clone();

    // Cold cache: the read path never awaits a provider probe.
    let started = std::time::Instant::now();
    let (status, cold) = call(&app, Method::GET, "/api/quotas", None).await;
    let elapsed = started.elapsed();
    println!("cold cache-first GET elapsed = {elapsed:?}");
    assert_eq!(status, StatusCode::OK, "{cold:?}");
    let cold = cold.unwrap();
    assert_no_nulls(&cold, "$");
    assert!(
        elapsed < std::time::Duration::from_millis(300),
        "a cache-first GET must not await a probe: {elapsed:?}"
    );
    assert_eq!(
        cold["data"]["refreshing"], true,
        "a missing snapshot reports the background refresh: {cold}"
    );
    // The provider set still comes from credentials/config (it needs no probe),
    // but nothing in it carries live probe data yet.
    let cold_openrouter = find_provider(&cold, "openrouter");
    assert!(
        cold_openrouter.get("cached").is_none(),
        "nothing has been probed yet: {cold_openrouter}"
    );
    assert!(
        cold_openrouter.get("windows").is_none(),
        "a cold snapshot carries no live windows: {cold_openrouter}"
    );
    assert!(
        find_provider(&cold, "deepseek").get("balances").is_none(),
        "a cold snapshot carries no live balance: {cold}"
    );

    // The background pass fills the snapshot; bounded poll instead of a sleep.
    let mut polled = Value::Null;
    for _ in 0..80 {
        let (status, body) = call(&app, Method::GET, "/api/quotas", None).await;
        assert_eq!(status, StatusCode::OK);
        let body = body.unwrap();
        if body["data"].get("refreshing").is_none() {
            polled = body;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        !polled.is_null(),
        "the background refresh never completed within 2 s"
    );
    assert_no_nulls(&polled, "$");
    let openrouter = find_provider(&polled, "openrouter");
    assert!(
        openrouter["windows"]
            .as_array()
            .is_some_and(|windows| !windows.is_empty()),
        "the background refresh must land the probed windows: {openrouter}"
    );
    assert_eq!(
        openrouter["cached"], true,
        "the polled read serves the cache: {openrouter}"
    );

    // Inside the TTL another GET re-probes nothing.
    let probes = counters.openrouter_key.load(Ordering::SeqCst);
    assert_eq!(probes, 1, "exactly one probe pass ran");
    let (status, warm) = call(&app, Method::GET, "/api/quotas", None).await;
    assert_eq!(status, StatusCode::OK);
    let warm = warm.unwrap();
    assert!(
        warm["data"].get("refreshing").is_none(),
        "a fresh snapshot needs no refresh: {warm}"
    );
    assert_eq!(counters.openrouter_key.load(Ordering::SeqCst), probes);
    assert_eq!(counters.deepseek_balance.load(Ordering::SeqCst), 1);

    // `?refresh=true` stays blocking and re-probes.
    let (status, forced) = call(&app, Method::GET, "/api/quotas?refresh=true", None).await;
    assert_eq!(status, StatusCode::OK);
    let forced = forced.unwrap();
    assert_eq!(find_provider(&forced, "openrouter")["cached"], false);
    assert_eq!(counters.openrouter_key.load(Ordering::SeqCst), probes + 1);

    // `POST /api/quotas/refresh` returns the fresh snapshot synchronously too.
    let (status, posted) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK);
    let posted = posted.unwrap();
    assert_no_nulls(&posted, "$");
    assert_eq!(find_provider(&posted, "openrouter")["cached"], false);
    assert_eq!(counters.openrouter_key.load(Ordering::SeqCst), probes + 2);
}

#[tokio::test]
async fn quotas_aggregates_opencode_go_local_usage_and_captured_rate_limits() {
    let harness = setup_harness().await;
    let app = router(harness.state.clone());

    // Prime the cache: `GET /api/quotas` is cache-first and never probes, so the
    // blocking `POST /api/quotas/refresh` is the path that fills the snapshot.
    let (status, resp) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{resp:?}");
    let body = resp.unwrap();
    assert_no_nulls(&body, "$");

    let summary = &body["data"]["summary"];
    assert!((summary["spend5hUsd"].as_f64().unwrap() - 0.25).abs() < 1e-6);
    assert!((summary["spend24hUsd"].as_f64().unwrap() - 0.75).abs() < 1e-6);
    assert!((summary["spend7dUsd"].as_f64().unwrap() - 1.75).abs() < 1e-6);
    assert!((summary["spend30dUsd"].as_f64().unwrap() - 3.75).abs() < 1e-6);

    let go = find_provider(&body, "opencode-go");
    // `opencode-go` is a live-capability provider: the usage endpoint
    // (`/zen/go/v1/usage`) reports rolling/weekly/monthly percent windows.
    assert_eq!(go["capability"], "live_api");
    assert_eq!(go["status"], "ok");
    assert_eq!(go["cached"], false);
    assert!(
        go["capabilityNote"]
            .as_str()
            .unwrap()
            .contains("OpenCode Go")
    );
    let windows = go["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 3, "{windows:?}");
    let expected_windows = [
        (
            "rolling",
            "5-Hour Rolling",
            0.0_f64,
            100.0_f64,
            1_794_678_459_000_i64,
        ),
        ("weekly", "Weekly", 79.0, 21.0, 1_794_787_200_000),
        ("monthly", "Monthly", 46.0, 54.0, 1_796_691_596_000),
    ];
    for (index, (id, label, used, remaining, reset_at_ms)) in
        expected_windows.into_iter().enumerate()
    {
        let window = &windows[index];
        assert_eq!(window["id"], id);
        assert_eq!(window["label"], label);
        assert_eq!(window["unit"], "percent");
        assert_eq!(window["limit"], 100.0);
        assert_eq!(window["usedPercent"], used, "{id}");
        assert_eq!(window["remainingPercent"], remaining, "{id}");
        assert_eq!(window["resetAtMs"], reset_at_ms, "{id}");
        assert_eq!(window["limited"], false, "{id}");
    }
    // Captured rate-limit telemetry still rides along on the live card.
    assert_eq!(go["rateLimit"]["modelId"], "glm-5");
    assert_eq!(go["rateLimit"]["requestsLimit"], 120);
    assert_eq!(go["rateLimit"]["requestsRemaining"], 98);
    assert_eq!(go["rateLimit"]["tokensLimit"], 200_000);
    assert_eq!(go["rateLimit"]["tokensRemaining"], 185_500);

    let usage = &go["localUsage"];
    assert_eq!(usage["fiveHours"]["steps"], 1);
    assert_eq!(usage["fiveHours"]["totalTokens"], 1500);
    assert_eq!(usage["day"]["steps"], 2);
    assert_eq!(usage["day"]["totalTokens"], 4500);
    assert_eq!(usage["week"]["steps"], 3);
    assert_eq!(usage["week"]["totalTokens"], 8500);
    assert_eq!(usage["month"]["steps"], 4);
    assert_eq!(usage["month"]["totalTokens"], 14500);
    assert_eq!(usage["allTime"]["steps"], 5);
    assert_eq!(usage["allTime"]["totalTokens"], 24500);
    assert!((usage["allTime"]["costUsd"].as_f64().unwrap() - 7.75).abs() < 1e-6);

    let top_models = usage["topModels"].as_array().unwrap();
    assert_eq!(top_models[0]["modelID"], "qwen3-coder");
    assert_eq!(top_models[1]["modelID"], "kimi-k2.5");
    assert_eq!(top_models[2]["modelID"], "glm-5");
}

/// Live-capability provider cards: `openrouter`, `deepseek` and Antigravity.
pub(crate) fn assert_live_provider_cards(refreshed: &Value) {
    let openrouter = find_provider(refreshed, "openrouter");
    assert_eq!(openrouter["status"], "ok");
    assert_eq!(openrouter["capability"], "live_api");
    assert_eq!(openrouter["cached"], false);
    assert_eq!(openrouter["hasManagementKey"], false);
    assert_eq!(openrouter["keyLabel"], "openrouter-prod");
    assert_eq!(openrouter["rateLimitRule"], "200 req / 10s");
    assert_eq!(openrouter["windows"][0]["remaining"], 62.5);
    assert_eq!(openrouter["spendSummary"]["daily"], 1.5);

    let deepseek = find_provider(refreshed, "deepseek");
    assert_eq!(deepseek["status"], "ok");
    assert_eq!(deepseek["balances"][0]["currency"], "USD");
    assert_eq!(deepseek["balances"][0]["total"], 19.5);
    assert_eq!(deepseek["balances"][0]["granted"], 2.0);
    assert_eq!(deepseek["balances"][0]["toppedUp"], 17.5);

    let antigravity = find_provider(refreshed, ANTIGRAVITY_PROVIDER_ID);
    assert_eq!(antigravity["capability"], "live_api");
    assert_eq!(antigravity["status"], "ok");
    assert_eq!(antigravity["keyLabel"], "quota-user@example.com");
    assert!(!antigravity["accounts"].as_array().unwrap().is_empty());
    assert!(!antigravity["windows"].as_array().unwrap().is_empty());
}
