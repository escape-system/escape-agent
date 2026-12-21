use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::header::COOKIE;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::routing::get;
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_server::{AppState, router};
use escape_store::{NewCredential, Store};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;
use tokio::net::TcpListener;

use crate::support::{assert_no_nulls, call, find_provider};

struct OpenDesignHarness {
    _db: tempfile::TempDir,
    _cfg: tempfile::TempDir,
    app: Router,
    workspace_calls: Arc<AtomicUsize>,
    usage_calls: Arc<AtomicUsize>,
}

async fn setup_opendesign_harness() -> OpenDesignHarness {
    let workspace_calls = Arc::new(AtomicUsize::new(0));
    let usage_calls = Arc::new(AtomicUsize::new(0));
    let ws_ctr = Arc::clone(&workspace_calls);
    let use_ctr = Arc::clone(&usage_calls);
    let base_url = spawn_opendesign_mock(ws_ctr, use_ctr).await;

    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "providers": {
                "opendesign": {
                    "name": "OpenDesign",
                    "settings": { "baseURL": format!("{base_url}/v1") }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let home = cfg_dir.path().to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home);
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        cfg_dir.path().join("xdg").to_string_lossy().into_owned(),
    );
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());
    let config = Arc::new(
        ConfigService::load(LoadOptions {
            directory: cfg_dir.path().to_path_buf(),
            env,
        })
        .unwrap(),
    );
    let snapshot = json!({
        "opendesign": {
            "name": "OpenDesign",
            "models": {
                "deepseek-v4.1-flash-1214": {
                    "id": "deepseek-v4.1-flash-1214",
                    "api": {
                        "chat-completions": {
                            "base_url": format!("{base_url}/v1"),
                            "sdk": {"opencodeai": "@opencode/ai/openai-compatible"}
                        }
                    }
                }
            }
        }
    });
    let catalog = Arc::new(Catalog::from_snapshot(&snapshot.to_string()).unwrap());

    // Two API keys in the pool: workspace quota probe must still run at most once.
    for (id, key, active) in [
        ("cred_od_1", "od-api-1", true),
        ("cred_od_2", "od-api-2", false),
    ] {
        store
            .create_credential(NewCredential {
                id: Some(id.to_owned()),
                integration_id: "opendesign".to_owned(),
                label: Some(id.to_owned()),
                value: json!({ "type": "key", "key": key }),
                active: Some(active),
            })
            .await
            .unwrap();
    }

    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 42,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        cfg_dir.path().to_path_buf(),
    )
    .with_store(Arc::clone(&store))
    .with_config(config)
    .with_catalog(catalog)
    .with_llm(Arc::new(SharedLlmClient::new(LlmClient::new().unwrap())));
    OpenDesignHarness {
        _db: db,
        _cfg: cfg_dir,
        app: router(state),
        workspace_calls,
        usage_calls,
    }
}

async fn spawn_opendesign_mock(ws_ctr: Arc<AtomicUsize>, use_ctr: Arc<AtomicUsize>) -> String {
    let upstream = Router::new()
        .route(
            "/api/v1/workspaces/current",
            get(move |headers: HeaderMap| {
                let ctr = Arc::clone(&ws_ctr);
                async move {
                    if headers.get(COOKIE).and_then(|v| v.to_str().ok())
                        != Some("__Secure-better-auth.session_token=od-session-secret")
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": "bad"})),
                        );
                    }
                    ctr.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "workspaceId": "ws_od_1",
                            "workspaceName": "Go Workspace",
                            "personalMembershipTier": "go"
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/v1/workspaces/ws_od_1/billing/coding-plan-usage",
            get(move |headers: HeaderMap| {
                let ctr = Arc::clone(&use_ctr);
                async move {
                    if headers
                        .get("x-vela-workspace-id")
                        .and_then(|v| v.to_str().ok())
                        != Some("ws_od_1")
                    {
                        return (StatusCode::FORBIDDEN, axum::Json(json!({"error": "ws"})));
                    }
                    ctr.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "workspaceId": "ws_od_1",
                            "eligible": true,
                            "tier": "go",
                            "windows": [
                                {
                                    "durationSeconds": 18_000,
                                    "usedCredits": "500",
                                    "limitCredits": "50000",
                                    "remainingCredits": "49500",
                                    "resetsAt": "2026-12-21T02:00:00.000Z"
                                },
                                {
                                    "durationSeconds": 604_800,
                                    "usedCredits": "10451",
                                    "limitCredits": "150000",
                                    "remainingCredits": "139549",
                                    "resetsAt": "2026-12-22T00:00:00.000Z"
                                }
                            ]
                        })),
                    )
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });
    base_url
}

#[tokio::test]
async fn opendesign_session_token_lifecycle_and_coding_plan_probe() {
    let harness = setup_opendesign_harness().await;
    let app = &harness.app;

    // Without a session token, the billing API is never called.
    let (status, initial) = call(app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{initial:?}");
    let initial = initial.unwrap();
    assert_no_nulls(&initial, "$");
    let od = find_provider(&initial, "opendesign");
    assert_eq!(od["status"], "local_only");
    assert_eq!(od["hasSessionToken"], false);
    assert_eq!(harness.workspace_calls.load(Ordering::SeqCst), 0);

    // Blank token rejected with 400.
    let (status, _) = call(
        app,
        Method::PUT,
        "/api/quotas/opendesign/session-token",
        Some(json!({ "token": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Save session token -> refresh queries workspace + coding-plan-usage once.
    let (status, put_resp) = call(
        app,
        Method::PUT,
        "/api/quotas/opendesign/session-token",
        Some(json!({ "token": "od-session-secret" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{put_resp:?}");
    assert_eq!(put_resp.unwrap()["data"]["configured"], true);

    let (status, refreshed) = call(app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{refreshed:?}");
    let refreshed = refreshed.unwrap();
    assert_no_nulls(&refreshed, "$");
    assert!(!refreshed.to_string().contains("od-session-secret"));
    assert_eq!(harness.workspace_calls.load(Ordering::SeqCst), 1);
    assert_eq!(harness.usage_calls.load(Ordering::SeqCst), 1);

    let od_live = find_provider(&refreshed, "opendesign");
    assert_eq!(od_live["status"], "ok");
    assert_eq!(od_live["hasSessionToken"], true);
    assert_eq!(od_live["sessionTokenSource"], "credential");
    assert_eq!(od_live["keyLabel"], "Go Workspace (go)");
    assert_eq!(od_live["rateLimitRule"], "10 concurrent slots");
    let windows = od_live["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0]["id"], "rolling_5h");
    assert_eq!(windows[0]["remaining"], 49_500.0);
    assert_eq!(windows[1]["id"], "weekly_7d");
    assert_eq!(windows[1]["remaining"], 139_549.0);

    // Synthetic integration id never leaks into `/api/integration`.
    let (status, integrations) = call(app, Method::GET, "/api/integration", None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = integrations.unwrap()["data"].as_array().unwrap().clone();
    assert!(rows.iter().all(|row| row["id"] != "opendesign-session"));

    // Clear removes stored token and invalidates cache.
    let (status, _) = call(
        app,
        Method::DELETE,
        "/api/quotas/opendesign/session-token",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, cleared) = call(app, Method::GET, "/api/quotas", None).await;
    assert_eq!(status, StatusCode::OK);
    let cleared = cleared.unwrap();
    let cleared_od = find_provider(&cleared, "opendesign");
    assert_eq!(cleared_od["hasSessionToken"], false);
}
