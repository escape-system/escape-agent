use super::{oauth_credential, serve};
use crate::config::AntigravityConfig;
use crate::constants::{ANTIGRAVITY_METHOD_ID, ANTIGRAVITY_PROVIDER_ID, AntigravityEndpoints};
use crate::oauth::AntigravityTokenExchange;
use crate::service::{AntigravityService, now_ms};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use escape_store::{NewCredential, Store};
use serde_json::{Value, json};
use std::sync::Arc;

#[tokio::test]
async fn token_refresh_preserves_credential_metadata_and_persists_the_row() {
    let base = serve(Router::new().route(
        "/token",
        post(|| async {
            (
                StatusCode::OK,
                Json(json!({ "access_token": "ya29.fresh", "expires_in": 3600 })),
            )
        }),
    ))
    .await;

    let store = Arc::new(Store::open_memory().await.expect("store"));
    let created = store
        .create_credential(NewCredential {
            id: None,
            integration_id: ANTIGRAVITY_PROVIDER_ID.to_owned(),
            label: Some("work".to_owned()),
            value: oauth_credential("user@example.com"),
            active: Some(true),
        })
        .await
        .expect("create credential");
    let cred_id = created
        .get("id")
        .and_then(Value::as_str)
        .expect("credential id")
        .to_owned();

    let svc = AntigravityService::in_memory_for_test(
        Some(store.clone()),
        AntigravityConfig::default(),
        AntigravityEndpoints::mock(&base),
    )
    .await
    .expect("svc");
    assert_eq!(svc.account_count(), 1);

    let creds = svc
        .credentials_for_account(0, true)
        .await
        .expect("refreshed credentials");
    assert_eq!(creds.access_token, "ya29.fresh");

    let row = store
        .get_credential(&cred_id)
        .await
        .expect("read credential")
        .expect("credential row");
    let value = row.get("value").expect("value");
    assert_eq!(
        value.get("access").and_then(Value::as_str),
        Some("ya29.fresh")
    );
    assert!(
        value.get("expires").and_then(Value::as_i64).unwrap_or(0) > 1,
        "expiry must be rewritten by the durable commit: {value}"
    );
    assert_eq!(
        value.pointer("/metadata/email").and_then(Value::as_str),
        Some("user@example.com"),
        "refresh must not drop credential metadata: {value}"
    );
    assert_eq!(
        value.pointer("/metadata/projectId").and_then(Value::as_str),
        Some("proj-1")
    );
    assert_eq!(
        value
            .pointer("/metadata/managedProjectId")
            .and_then(Value::as_str),
        Some("managed-9")
    );
    assert_eq!(
        value.get("methodID").and_then(Value::as_str),
        Some(ANTIGRAVITY_METHOD_ID)
    );
}

#[tokio::test]
async fn background_maintenance_is_a_noop_when_disabled() {
    let svc = AntigravityService::in_memory_for_test(
        None,
        AntigravityConfig {
            proactive_token_refresh: false,
            quota_refresh_interval_minutes: 0,
            ..AntigravityConfig::default()
        },
        AntigravityEndpoints::default(),
    )
    .await
    .expect("svc");
    assert!(!svc.spawn_background_maintenance());
}

#[tokio::test]
async fn proactive_refresh_skips_tokens_outside_the_buffer() {
    let base = serve(Router::new().route(
        "/token",
        post(|| async {
            (
                StatusCode::OK,
                Json(json!({ "access_token": "ya29.fresh", "expires_in": 3600 })),
            )
        }),
    ))
    .await;

    let svc = AntigravityService::in_memory_for_test(
        None,
        AntigravityConfig::default(),
        AntigravityEndpoints::mock(&base),
    )
    .await
    .expect("svc");
    svc.upsert_exchange_result(
        AntigravityTokenExchange {
            refresh: "1//tok|proj-1".to_owned(),
            refresh_token: "1//tok".to_owned(),
            access: "ya29.valid".to_owned(),
            expires: now_ms() + 3_600_000,
            email: Some("fresh@example.com".to_owned()),
            project_id: "proj-1".to_owned(),
            explicit_project_id: Some("proj-1".to_owned()),
            managed_project_id: None,
        },
        None,
    )
    .await
    .expect("account");

    // Buffer far below remaining lifetime → nothing to refresh, no upstream hit.
    let refreshed = svc.proactive_refresh_tokens(60_000).await.expect("sweep");
    assert_eq!(refreshed, 0);

    // Buffer above remaining lifetime → the account is refreshed.
    let refreshed = svc
        .proactive_refresh_tokens(7_200_000)
        .await
        .expect("sweep");
    assert_eq!(refreshed, 1);
}

#[tokio::test]
async fn token_refresh_coordinator_cleans_inflight_after_future_drop() {
    use crate::auth::OAuthAuthDetails;
    use crate::token::TokenRefreshCoordinator;
    use tokio::sync::Notify;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let base = serve(Router::new().route(
        "/token",
        post({
            let entered = entered.clone();
            let release = release.clone();
            let calls = calls.clone();
            move || {
                let entered = entered.clone();
                let release = release.clone();
                let calls = calls.clone();
                async move {
                    if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        entered.notify_waiters();
                        release.notified().await;
                    }
                    (
                        StatusCode::OK,
                        Json(json!({ "access_token": "ya29.recovered", "expires_in": 3600 })),
                    )
                }
            }
        }),
    ))
    .await;

    let coord = Arc::new(TokenRefreshCoordinator::new());
    let http = reqwest::Client::new();
    let auth = OAuthAuthDetails {
        refresh: "1//cancel-test|p".to_owned(),
        access: None,
        expires: None,
    };

    let coord1 = coord.clone();
    let http1 = http.clone();
    let url1 = format!("{base}/token");
    let auth1 = auth.clone();
    let handle = tokio::spawn(async move {
        coord1
            .refresh_access_token(&http1, &url1, &auth1, 1000)
            .await
    });
    entered.notified().await;
    handle.abort();
    let _ = handle.await;

    release.notify_waiters();
    let recovered = coord
        .refresh_access_token(&http, &format!("{base}/token"), &auth, 2000)
        .await
        .expect("subsequent refresh must not remain wedged");
    assert_eq!(recovered.access, "ya29.recovered");
}
