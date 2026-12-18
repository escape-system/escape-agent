use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_antigravity::{AntigravityTokenExchange, overlay_catalog_models};
use escape_llm::{Catalog, LlmClient, LlmEvent, LlmMessage, LlmRequest};
use escape_server::router;
use futures_util::StreamExt;
use serde_json::Value;

use crate::support::{call, seed_account, setup_harness};

/// A rate-limited account exposes one derived `cooldownUntilMs`: the maximum of
/// its still-future `rateLimits` deadlines. An account that is not cooling omits
/// the field entirely (never null).
///
/// The cooldown is produced the real way — the mock upstream answers the first
/// `streamGenerateContent` with `429`, the gateway marks that account, and the
/// request fails over to the second account.
#[tokio::test]
async fn antigravity_accounts_expose_the_max_rate_limit_deadline_as_a_cooldown() {
    let harness = setup_harness().await;
    seed_account(&harness.service, "primary@example.com", "proj-primary").await;
    seed_account(&harness.service, "backup@example.com", "proj-backup").await;

    let mut catalog = Catalog::from_snapshot("{}").unwrap();
    overlay_catalog_models(&mut catalog, None);
    let llm = LlmClient::new().unwrap();
    llm.set_hook(Some(Arc::clone(&harness.service) as _));
    let shared_llm = escape_llm::SharedLlmClient::new(llm.clone());
    let resolved = shared_llm
        .resolve_model(&catalog, "google/antigravity-gemini-3.1-pro#low")
        .unwrap();
    let mut req = LlmRequest::new(resolved);
    req.messages = vec![LlmMessage::user("hello")];
    let mut stream = llm.stream(req).await.unwrap();
    let mut collected = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            collected.push_str(&delta);
        }
    }
    assert_eq!(
        collected, "Hello from Antigravity HTTP!",
        "failover succeeded"
    );

    let app = router(harness.state.clone());
    let (status, body) = call(&app, Method::GET, "/api/antigravity/accounts", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let accounts = body.unwrap()["data"]["accounts"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(accounts.len(), 2, "{accounts:?}");

    let cooling: Vec<&Value> = accounts
        .iter()
        .filter(|account| account.get("cooldownUntilMs").is_some())
        .collect();
    assert_eq!(
        cooling.len(),
        1,
        "exactly the rate-limited account carries a cooldown: {accounts:?}"
    );
    let now = escape_types::now_millis();
    let deadline = cooling[0]["cooldownUntilMs"].as_i64().expect("epoch ms");
    assert!(
        deadline > now,
        "the cooldown is a future deadline: {deadline} vs {now}"
    );
    // It equals the maximum still-future entry of the raw per-key map, which is
    // also on the wire: the derived field invents nothing.
    let raw_max = cooling[0]["rateLimits"]
        .as_object()
        .expect("rateLimits")
        .values()
        .filter_map(Value::as_i64)
        .filter(|until| *until > now)
        .max()
        .expect("at least one future deadline");
    assert_eq!(deadline, raw_max, "{}", cooling[0]);
    // The healthy account omits the field.
    let healthy = accounts
        .iter()
        .find(|account| account.get("cooldownUntilMs").is_none())
        .expect("one account is not cooling");
    assert_eq!(healthy["enabled"], true, "{healthy}");
}

/// An empty pool cannot answer a refresh, and that is a conflict with the pool
/// state (`409`, kind `no_accounts`) rather than a missing resource. A specific
/// unknown account id — and an `?id=` filter that matches nothing — stay `404`.
#[tokio::test]
async fn antigravity_empty_pool_conflicts_and_unknown_accounts_are_not_found() {
    let harness = setup_harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(&app, Method::POST, "/api/antigravity/quotas", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    let body = body.unwrap();
    assert_eq!(body["_tag"], "InvalidRequestError");
    assert_eq!(body["kind"], "no_accounts");

    // `models/refresh` runs the same upstream probe, so it reports the same conflict.
    let (status, body) = call(&app, Method::POST, "/api/antigravity/models/refresh", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert_eq!(body.unwrap()["kind"], "no_accounts");

    // Reading an empty pool succeeds; no probe ran, so no report and no error.
    let (status, body) = call(&app, Method::GET, "/api/antigravity/quotas", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let data = body.unwrap()["data"].clone();
    assert_eq!(data["accounts"].as_array().unwrap().len(), 0);
    assert!(data.get("report").is_none(), "no probe ran, so no report");
    assert!(data.get("error").is_none(), "{data:?}");

    // `?refresh=true` reports the failed probe instead of inventing a refresh.
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/antigravity/quotas?refresh=true",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let data = body.unwrap()["data"].clone();
    assert!(data.get("report").is_none(), "{data:?}");
    assert!(
        data["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "a failed refresh must be reported: {data:?}"
    );

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/antigravity/accounts/nobody@example.com/select",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "AntigravityAccountNotFoundError");

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/antigravity/quotas?id=nobody@example.com",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "AntigravityAccountNotFoundError");
}

/// `GET /api/antigravity/quotas` filters by `?id=` (index, email, label or hash)
/// and only adds `report` when `?refresh=true` actually ran the live probe.
#[tokio::test]
async fn antigravity_quota_reads_filter_by_id_and_refresh_reports_the_probe() {
    let harness = setup_harness().await;
    seed_account(&harness.service, "quota@example.com", "proj-quota").await;
    let app = router(harness.state.clone());

    let (status, body) = call(&app, Method::GET, "/api/antigravity/quotas", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let data = body.unwrap()["data"].clone();
    assert_eq!(data["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(data["accounts"][0]["email"], "quota@example.com");
    assert!(data.get("report").is_none(), "{data:?}");
    assert!(data.get("discoveredModels").is_some(), "{data:?}");

    for wanted in ["quota@example.com", "0"] {
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("/api/antigravity/quotas?id={wanted}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "id={wanted}: {body:?}");
        let data = body.unwrap()["data"].clone();
        let accounts = data["accounts"].as_array().unwrap();
        assert_eq!(accounts.len(), 1, "id={wanted}");
        assert_eq!(accounts[0]["email"], "quota@example.com");
    }

    // `?refresh=false` is the cached read.
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/antigravity/quotas?refresh=false",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(body.unwrap()["data"].get("report").is_none());

    // `?refresh=true` runs the probe and returns its truthful outcome.
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/antigravity/quotas?refresh=true",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let data = body.unwrap()["data"].clone();
    let report = data.get("report").expect("refresh must report its outcome");
    assert!(
        report["discoveredModelCount"].as_u64().unwrap_or(0) >= 1,
        "{report:?}"
    );
    assert_eq!(
        report["accounts"].as_array().unwrap().len(),
        1,
        "{report:?}"
    );
    assert!(data.get("error").is_none(), "{data:?}");
    assert_eq!(data["accounts"][0]["email"], "quota@example.com");

    // The filter composes with the refresh.
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/antigravity/quotas?refresh=true&id=quota@example.com",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let data = body.unwrap()["data"].clone();
    assert!(data.get("report").is_some(), "{data:?}");
    assert_eq!(data["accounts"].as_array().unwrap().len(), 1);
}

/// `tier` must reach the wire. `loadCodeAssist` reports `currentTier`, the
/// service caches it on the account, and `/api/antigravity/accounts` serializes
/// it; before that probe the field is omitted, never `null`.
///
/// The account is seeded with no project ID on purpose: an explicit `projectId`
/// short-circuits `loadCodeAssist`, so only a project-less account exercises the
/// producer the mock answers (`currentTier: standard-tier`).
#[tokio::test]
async fn antigravity_accounts_expose_the_tier_reported_by_load_code_assist() {
    let harness = setup_harness().await;
    harness
        .service
        .upsert_exchange_result(
            AntigravityTokenExchange {
                refresh: "1//tier_refresh".to_owned(),
                refresh_token: "1//tier_refresh".to_owned(),
                access: "ya29.tier_access".to_owned(),
                expires: 4_000_000_000_000,
                email: Some("tier@example.com".to_owned()),
                project_id: String::new(),
                explicit_project_id: None,
                managed_project_id: None,
            },
            None,
        )
        .await
        .expect("account seeded");
    let app = router(harness.state.clone());

    // No probe has run, so the tier is unknown and the optional field is absent.
    let (status, body) = call(&app, Method::GET, "/api/antigravity/accounts", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let account = body.unwrap()["data"]["accounts"][0].clone();
    assert!(account.get("tier").is_none(), "{account:?}");

    // The refresh resolves the project through `loadCodeAssist`, which also
    // reports the subscription tier the mock serves.
    let (status, body) = call(&app, Method::POST, "/api/antigravity/models/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");

    let (status, body) = call(&app, Method::GET, "/api/antigravity/accounts", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let account = body.unwrap()["data"]["accounts"][0].clone();
    assert_eq!(
        account["tier"], "standard-tier",
        "expected the `currentTier` reported by loadCodeAssist on the wire: {account:?}"
    );
}
