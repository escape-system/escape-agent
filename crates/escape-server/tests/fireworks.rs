//! Offline HTTP scenario tests for Fireworks AI / Nexus routes and
//! `GET /api/experimental/usage/models` served-model rollups.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_server::{AppState, router};
use escape_store::{NewCredential, NewMessage, NewSession, Store};
use escape_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

async fn spawn_upstream(verify_hits: Arc<AtomicUsize>) -> String {
    let app = Router::new()
        .route(
            "/verifyApiKey",
            get(move |headers: HeaderMap| {
                verify_hits.fetch_add(1, Ordering::SeqCst);
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                async move {
                    if auth != "Bearer fw_server_key" {
                        return Response::builder()
                            .status(StatusCode::UNAUTHORIZED)
                            .body(Body::from("unauthorized"))
                            .expect("response");
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("x-fireworks-account-id", "accounts/team-fw")
                        .body(Body::empty())
                        .expect("response")
                }
            }),
        )
        .route(
            "/v1/accounts/team-fw/signals:batch",
            post(|headers: HeaderMap, body: axum::body::Bytes| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer fw_server_key" {
                    return Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .body(Body::from("forbidden"))
                        .expect("response");
                }
                let parsed: Value = serde_json::from_slice(&body).expect("json");
                assert_eq!(parsed["signals"].as_array().map(Vec::len), Some(1));
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .expect("response")
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn setup_app(
    base_url: &str,
    api_key: &str,
) -> (tempfile::TempDir, tempfile::TempDir, Router, Arc<Store>) {
    let db_dir = tempfile::tempdir().expect("db dir");
    let cfg_dir = tempfile::tempdir().expect("cfg dir");
    let config_json = json!({
        "providers": {
            "fireworks-ai": {
                "name": "Fireworks AI",
                "settings": {
                    "baseURL": format!("{base_url}/inference/v1")
                }
            }
        }
    });
    std::fs::write(cfg_dir.path().join("escape.json"), config_json.to_string())
        .expect("write config");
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
        .expect("config"),
    );
    let snapshot = json!({
        "fireworks-ai": {
            "name": "Fireworks AI",
            "models": {
                "auto": {
                    "id": "auto",
                    "api": {
                        "chat-completions": {
                            "base_url": format!("{base_url}/inference/v1"),
                            "sdk": {"aisdk": "@ai-sdk/fireworks"}
                        }
                    }
                }
            }
        }
    });
    let catalog = Catalog::from_snapshot(&snapshot.to_string()).expect("catalog");
    let store = Arc::new(
        Store::open(&db_dir.path().join("db.sqlite"))
            .await
            .expect("store"),
    );
    store
        .create_credential(NewCredential {
            id: Some("cred_fw_1".to_owned()),
            integration_id: "fireworks-ai".to_owned(),
            label: Some("primary".to_owned()),
            value: json!({ "type": "key", "key": api_key }),
            active: Some(true),
        })
        .await
        .expect("create cred");

    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 99,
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
    .without_web_dist()
    .with_store(Arc::clone(&store))
    .with_config(config)
    .with_catalog(Arc::new(catalog))
    .with_llm(Arc::new(SharedLlmClient::new(
        LlmClient::new().expect("llm"),
    )));

    (db_dir, cfg_dir, router(state), store)
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.expect("response");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1 << 20).await.expect("body");
    let json = serde_json::from_slice(&bytes).expect("json");
    (status, json)
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn fireworks_account_is_cached_signals_send_atomically_and_usage_reports_served_models() {
    let verify_hits = Arc::new(AtomicUsize::new(0));
    let base_url = spawn_upstream(Arc::clone(&verify_hits)).await;
    let (_db, _cfg, app, store) = setup_app(&base_url, "fw_server_key").await;

    // 1. Account lookup caches /verifyApiKey and never returns key material.
    let (status, body) = send(
        &app,
        Request::builder()
            .uri("/api/provider/fireworks/account")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["accountID"], "team-fw");
    assert!(!body.to_string().contains("fw_server_key"));

    let (status2, _) = send(
        &app,
        Request::builder()
            .uri("/api/provider/fireworks/account")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(
        verify_hits.load(Ordering::SeqCst),
        1,
        "expected cached account lookup"
    );

    // 2. Signals endpoint accepts single signal and validates text-value rejection.
    let (sig_status, sig_body) = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/provider/fireworks/signals")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "session_id": "ses_fw_demo",
                    "external_event_id": "evt_ok_1",
                    "signal_name": "task_passed",
                    "value": { "bool_value": true }
                })
                .to_string(),
            ))
            .expect("req"),
    )
    .await;
    assert_eq!(sig_status, StatusCode::OK, "{sig_body}");
    assert_eq!(sig_body["data"]["accepted"], true);
    assert_eq!(sig_body["data"]["accountID"], "team-fw");
    assert_eq!(sig_body["data"]["count"], 1);

    let (bad_status, _) = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/provider/fireworks/signals")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "session_id": "ses_fw_demo",
                    "external_event_id": "evt_bad_1",
                    "signal_name": "note",
                    "value": { "text_value": "not allowed" }
                })
                .to_string(),
            ))
            .expect("req"),
    )
    .await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);

    // 3. Usage endpoint omits `servedModels` before any routed message exists.
    let (u0_status, u0_body) = send(
        &app,
        Request::builder()
            .uri("/api/experimental/usage/models?days=7")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(u0_status, StatusCode::OK);
    assert!(u0_body["data"].get("servedModels").is_none());

    // 4. Persisted routed assistant message surfaces in `servedModels`.
    let now = now_millis();
    store
        .create_session(NewSession {
            id: "ses_fw_usage".to_owned(),
            parent_id: None,
            project_id: "prj_fw_test".to_owned(),
            directory: std::env::temp_dir().to_string_lossy().into_owned(),
            title: None,
            agent: Some("engineer".to_owned()),
            model: None,
            metadata: None,
            permissions: None,
            time_created: now,
        })
        .await
        .expect("session");
    store
        .append_message(NewMessage {
            id: "msg_fw_1".to_owned(),
            session_id: "ses_fw_usage".to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": { "created": now, "completed": now + 100 },
                "agent": "engineer",
                "model": { "providerID": "fireworks-ai", "id": "auto" },
                "tokens": { "input": 100, "output": 25, "reasoning": 5, "cache": { "read": 0, "write": 0 } },
                "cost": 0.00125,
                "native": { "routing": { "servedModel": "glm-5p3-flash", "traceId": "tr_abc" } }
            }),
            time_created: now,
        })
        .await
        .expect("append msg");

    let (u1_status, u1_body) = send(
        &app,
        Request::builder()
            .uri("/api/experimental/usage/models?days=7")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(u1_status, StatusCode::OK);
    assert_eq!(u1_body["data"]["servedModels"][0]["modelGroup"], "auto");
    assert_eq!(
        u1_body["data"]["servedModels"][0]["servedModel"],
        "glm-5p3-flash"
    );
    assert_eq!(u1_body["data"]["servedModels"][0]["costUsd"], 0.00125);
}
