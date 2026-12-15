//! Unit tests for [`AntigravityService`](super::AntigravityService).

use super::{AntigravityService, now_ms};
use crate::config::AntigravityConfig;
use crate::constants::{ANTIGRAVITY_METHOD_ID, ANTIGRAVITY_PROVIDER_ID, AntigravityEndpoints};
use crate::oauth::AntigravityTokenExchange;
use axum::Router;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router as AxumRouter};
use oc_store::{NewCredential, Store};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::net::TcpListener;

async fn serve(app: AxumRouter) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

fn oauth_credential(email: &str) -> Value {
    json!({
        "type": "oauth",
        "methodID": ANTIGRAVITY_METHOD_ID,
        "refresh": "1//stored-token|proj-1",
        "access": "ya29.stale",
        "expires": 1,
        "metadata": {
            "email": email,
            "projectId": "proj-1",
            "managedProjectId": "managed-9"
        }
    })
}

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

async fn open_service_in_dir(dir: &std::path::Path, base: &str) -> AntigravityService {
    let dir_buf = dir.to_path_buf();
    AntigravityService::open(
        None,
        Some(dir_buf.clone()),
        Some(dir_buf),
        AntigravityEndpoints::mock(base),
    )
    .await
    .expect("open service")
}

fn resolve_hydrogen(svc: &AntigravityService) -> oc_llm::ResolvedModel {
    let mut catalog = oc_llm::Catalog::from_snapshot("{}").expect("empty");
    svc.overlay_catalog(&mut catalog);
    catalog
        .resolve("google/antigravity-gemini-4-hydrogen#xhigh")
        .expect("resolve hydrogen")
}

#[tokio::test(flavor = "multi_thread")]
async fn signature_cache_persists_across_service_restart() {
    use futures_util::StreamExt;
    use oc_llm::{ContentPart, LlmClient, LlmMessage, LlmRequest};

    let dir = tempfile::TempDir::new().expect("tempdir");
    let base = serve(Router::new().route(
        "/v1internal:streamGenerateContent",
        post(|| async {
            let sse = concat!(
                "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"call_persist_1\",\"name\":\"read\",\"args\":{\"path\":\"Cargo.toml\"}},\"thoughtSignature\":\"sig_persisted_restart_check_123456\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
                "data: [DONE]\n\n"
            );
            axum::response::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from(sse))
                .expect("sse")
        }),
    ))
    .await;

    {
        let svc = open_service_in_dir(dir.path(), &base).await;
        svc.upsert_exchange_result(
            AntigravityTokenExchange {
                refresh: "1//persist|proj-p".to_owned(),
                refresh_token: "1//persist".to_owned(),
                access: "ya29.persist".to_owned(),
                expires: now_ms() + 3_600_000,
                email: Some("persist@example.com".to_owned()),
                project_id: "proj-p".to_owned(),
                explicit_project_id: Some("proj-p".to_owned()),
                managed_project_id: None,
            },
            None,
        )
        .await
        .expect("add account");

        let client = LlmClient::new().expect("client");
        client.set_hook(Some(Arc::new(svc.clone())));

        let mut req = LlmRequest::new(resolve_hydrogen(&svc));
        req.options.cache_key = Some("ses_persist_1".to_owned());
        req.messages = vec![LlmMessage::user("hi")];
        let mut stream = client.stream(req).await.expect("stream");
        while stream.next().await.is_some() {}
    }

    assert!(
        dir.path()
            .join("antigravity-signature-cache.json")
            .is_file()
    );

    let reopened = open_service_in_dir(dir.path(), &base).await;
    let mut followup = LlmRequest::new(resolve_hydrogen(&reopened));
    followup.messages = vec![
        LlmMessage::user("hi"),
        LlmMessage::new(
            oc_llm::Role::Assistant,
            vec![ContentPart::tool_call(
                "call_persist_1",
                "read",
                json!({ "path": "Cargo.toml" }),
            )],
        ),
        LlmMessage::tool_result("call_persist_1", Some("read".to_owned()), "ok", false),
    ];

    let cfg = reopened.config();
    let sig_arc = reopened.signature_cache();
    let mut sig_guard = sig_arc.lock().expect("lock");
    let transformed = crate::transform::build_cloud_code_request(
        &followup,
        "proj-p",
        "ses_persist_1",
        &cfg,
        None,
        Some(&mut sig_guard),
        false,
        now_ms(),
    );
    assert_eq!(
        transformed.envelope["request"]["contents"][1]["parts"][0]["thoughtSignature"],
        "sig_persisted_restart_check_123456"
    );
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

#[test]
fn sticky_pid_offset_and_zero_based_find_account_and_search_guards() {
    use crate::AccountSelectionStrategy;
    use crate::accounts::{AccountManager, ModelFamily};
    use crate::config::AntigravityConfig;
    use crate::constants::HeaderStyle;
    use crate::search::{GoogleSearchOutput, SearchCitation, validate_search_urls};
    use crate::storage::{AccountMetadataV4, AccountStorageV4};
    use std::collections::HashMap;

    let cfg = AntigravityConfig {
        account_selection_strategy: AccountSelectionStrategy::Sticky,
        pid_offset_enabled: true,
        ..AntigravityConfig::default()
    };
    let mut mgr = AccountManager::from_storage(None, AccountStorageV4::default(), cfg);
    for (email, tok) in [("a@ex.com", "t-a"), ("b@ex.com", "t-b")] {
        let a = AccountMetadataV4 {
            email: Some(email.to_owned()),
            label: None,
            refresh_token: tok.to_owned(),
            project_id: None,
            managed_project_id: None,
            added_at: 0,
            last_used: 0,
            enabled: true,
            rate_limit_reset_times: HashMap::new(),
            cached_tier: None,
            cached_quota: None,
            verification_required: false,
            verification_required_at: None,
            verification_required_reason: None,
            verification_url: None,
            revoked: false,
            fingerprint: None,
            fingerprint_history: Vec::new(),
            token_hash: String::new(),
            store_credential_id: None,
        };
        mgr.upsert_account(a, false).expect("upsert");
    }

    // Strict 0-based `find_account` without ambiguous len fallback.
    assert_eq!(mgr.find_account("0"), Some(0));
    assert_eq!(mgr.find_account("1"), Some(1));
    assert_eq!(mgr.find_account("2"), None);

    let first = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "gemini-4-hydrogen",
            10_000,
            &[],
        )
        .expect("first");
    let second = mgr
        .select_for_request(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            "gemini-4-hydrogen",
            10_001,
            &[],
        )
        .expect("second");
    assert_eq!(
        first.index, second.index,
        "sticky cursor must not jump every call when pid_offset_enabled=true"
    );

    // Search URL validation and markdown link escaping.
    let err = validate_search_urls(&["javascript:alert(1)".to_owned()]).expect_err("js blocked");
    assert!(err.to_string().contains("scheme"));
    let md = GoogleSearchOutput {
        answer: "Answer".to_owned(),
        citations: vec![SearchCitation {
            title: "Evil [link]".to_owned(),
            uri: "https://ex.com/(a)".to_owned(),
        }],
        web_search_queries: Vec::new(),
        url_statuses: Vec::new(),
    }
    .to_markdown(None);
    assert!(md.contains(r"[Evil \[link\]](https://ex.com/%28a%29)"));
    let _unused: HashMap<String, usize> = HashMap::new();
}
