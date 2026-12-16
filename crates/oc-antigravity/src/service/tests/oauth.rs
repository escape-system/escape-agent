use super::serve;
use crate::config::AntigravityConfig;
use crate::constants::AntigravityEndpoints;
use crate::oauth::AntigravityTokenExchange;
use crate::service::{AntigravityService, now_ms};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;

#[tokio::test]
async fn load_code_assist_tier_reaches_list_accounts_status() {
    let base = serve(
        Router::new()
            .route(
                "/v1internal:loadCodeAssist",
                post(|| async {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "cloudaicompanionProject": { "id": "managed-42" },
                            "currentTier": { "id": "free-tier" }
                        })),
                    )
                }),
            )
            .route(
                "/v1internal:onboardUser",
                post(|| async {
                    (
                        StatusCode::OK,
                        Json(json!({ "done": true, "response": { "cloudaicompanionProject": { "id": "managed-42" } } })),
                    )
                }),
            ),
    )
    .await;

    let svc = AntigravityService::in_memory_for_test(
        None,
        AntigravityConfig::default(),
        AntigravityEndpoints::mock(&base),
    )
    .await
    .expect("svc");

    // No packed project id, so the project/tier resolution has to call `loadCodeAssist`.
    svc.upsert_exchange_result(
        AntigravityTokenExchange {
            refresh: "1//tok".to_owned(),
            refresh_token: "1//tok".to_owned(),
            access: "ya29.tok".to_owned(),
            expires: now_ms() + 3_600_000,
            email: Some("tier@example.com".to_owned()),
            project_id: String::new(),
            explicit_project_id: None,
            managed_project_id: None,
        },
        None,
    )
    .await
    .expect("account");

    let creds = svc.credentials_for_account(0, false).await.expect("creds");
    assert_eq!(creds.project_id, "managed-42");

    let accounts = svc.list_accounts_status().expect("status");
    assert_eq!(accounts[0].tier.as_deref(), Some("free-tier"));
    assert_eq!(accounts[0].project_id.as_deref(), Some("managed-42"));
}

#[tokio::test]
async fn complete_oauth_rejects_state_mismatch_and_returns_newly_added_summary() {
    let base = serve(
        Router::new()
            .route(
                "/token",
                post(|| async {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "access_token": "ya29.second",
                            "refresh_token": "1//second-refresh",
                            "expires_in": 3600
                        })),
                    )
                }),
            )
            .route(
                "/userinfo",
                axum::routing::get(|| async {
                    (
                        StatusCode::OK,
                        Json(json!({ "email": "second@example.com" })),
                    )
                }),
            )
            .route(
                "/v1internal:loadCodeAssist",
                post(|| async {
                    (
                        StatusCode::OK,
                        Json(json!({ "cloudaicompanionProject": { "id": "proj-2" } })),
                    )
                }),
            ),
    )
    .await;

    let svc = AntigravityService::in_memory_for_test(
        None,
        AntigravityConfig::default(),
        AntigravityEndpoints::mock(&base),
    )
    .await
    .expect("svc");

    // Seed account #0 first so newly added account is at index 1.
    svc.upsert_exchange_result(
        AntigravityTokenExchange {
            refresh: "1//first|proj-1".to_owned(),
            refresh_token: "1//first".to_owned(),
            access: "ya29.first".to_owned(),
            expires: now_ms() + 3_600_000,
            email: Some("first@example.com".to_owned()),
            project_id: "proj-1".to_owned(),
            explicit_project_id: Some("proj-1".to_owned()),
            managed_project_id: None,
        },
        None,
    )
    .await
    .expect("seed first");

    let prep_bad = svc
        .start_oauth(Some("proj-2".to_owned()), None, true, Some(0))
        .await
        .expect("prepare");
    let csrf_err = svc
        .complete_oauth(
            &prep_bad.attempt_id,
            Some("http://127.0.0.1:51121/oauth-callback?code=4/abc&state=forged_state"),
        )
        .await
        .expect_err("CSRF state mismatch must fail");
    assert!(
        csrf_err.to_string().contains("mismatch"),
        "unexpected err: {csrf_err}"
    );

    let prep_good = svc
        .start_oauth(Some("proj-2".to_owned()), None, true, Some(0))
        .await
        .expect("prepare 2");
    let parsed_auth = url::Url::parse(&prep_good.url).expect("parse auth url");
    let mut redirect_uri = String::new();
    let mut expected_state = String::new();
    for (k, v) in parsed_auth.query_pairs() {
        if k == "redirect_uri" {
            redirect_uri = v.into_owned();
        } else if k == "state" {
            expected_state = v.into_owned();
        }
    }
    let callback = format!("{redirect_uri}?code=4/good-code&state={expected_state}");
    let summary = svc
        .complete_oauth(&prep_good.attempt_id, Some(&callback))
        .await
        .expect("complete valid oauth");
    assert_eq!(summary.email.as_deref(), Some("second@example.com"));
}
