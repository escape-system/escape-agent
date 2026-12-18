use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, ProviderRateLimit, SharedLlmClient};
use escape_server::{AppState, router};
use escape_store::{NewCredential, NewMessage, NewSession, Store};
use escape_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let payload = match body {
        Some(val) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(val.to_string())
        }
        None => Body::empty(),
    };
    let res = app
        .clone()
        .oneshot(builder.body(payload).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, val)
}

async fn seed_anthropic_usage(store: &Store, cfg_dir: &std::path::Path, now: i64) {
    store
        .create_credential(NewCredential {
            id: Some("cred_ant_1".to_owned()),
            integration_id: "anthropic".to_owned(),
            label: Some("Work Key".to_owned()),
            value: json!({ "type": "key", "key": "sk-ant-work" }),
            active: Some(true),
        })
        .await
        .unwrap();
    store
        .create_credential(NewCredential {
            id: Some("cred_ant_2".to_owned()),
            integration_id: "anthropic".to_owned(),
            label: Some("Backup Key".to_owned()),
            value: json!({ "type": "key", "key": "sk-ant-backup" }),
            active: Some(false),
        })
        .await
        .unwrap();

    store
        .create_session(NewSession {
            id: "ses_q".to_owned(),
            parent_id: None,
            project_id: "prj_q".to_owned(),
            directory: cfg_dir.to_string_lossy().into_owned(),
            title: Some("usage".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({ "providerID": "anthropic", "id": "claude-sonnet-4" })),
            metadata: None,
            permissions: None,
            time_created: now - 10_000,
        })
        .await
        .unwrap();
    for (msg_id, cred_id, tokens, cost) in [
        ("msg_1", "cred_ant_1", 1200, 0.42),
        ("msg_2", "cred_ant_2", 300, 0.11),
    ] {
        store
            .append_message(NewMessage {
                id: msg_id.to_owned(),
                session_id: "ses_q".to_owned(),
                kind: "assistant".to_owned(),
                data: json!({
                    "role": "assistant",
                    "model": {
                        "providerID": "anthropic",
                        "id": "claude-sonnet-4",
                        "credentialID": cred_id
                    },
                    "tokens": { "input": tokens, "output": 100 },
                    "cost": cost,
                    "time": { "created": now - 1_000 }
                }),
                time_created: now - 1_000,
            })
            .await
            .unwrap();
    }
}

fn record_sample_limits(llm: &LlmClient, now: i64) {
    for (cred_id, rem, delta_ms) in [("cred_ant_1", 88, 0), ("cred_ant_2", 14, 500)] {
        llm.record_rate_limit(ProviderRateLimit {
            provider_id: "anthropic".to_owned(),
            credential_id: Some(cred_id.to_owned()),
            model_id: "claude-sonnet-4".to_owned(),
            observed_at_ms: now - delta_ms,
            status: 200,
            requests_limit: Some(100),
            requests_remaining: Some(rem),
            requests_reset_at_ms: None,
            requests_reset_raw: None,
            tokens_limit: None,
            tokens_remaining: None,
            tokens_reset_at_ms: None,
            tokens_reset_raw: None,
            retry_after_ms: None,
        });
    }
}

async fn setup_acp_manager(acp_dir: &std::path::Path) -> Arc<AntigravityAcpManager> {
    let default_prof =
        escape_antigravity::acp::AntigravityProfile::for_instance(acp_dir, "default");
    std::fs::create_dir_all(default_prof.token_path.parent().unwrap()).unwrap();
    std::fs::write(&default_prof.token_path, "{}").unwrap();
    let work_prof = escape_antigravity::acp::AntigravityProfile::for_instance(acp_dir, "work");
    std::fs::create_dir_all(work_prof.token_path.parent().unwrap()).unwrap();
    std::fs::write(&work_prof.token_path, "{}").unwrap();
    std::fs::write(
        acp_dir.join("acp-usage-cache.json"),
        json!({
            "work": {
                "available": true,
                "checked_at": "2026-12-15T01:00:00Z",
                "windows": [{
                    "id": "session",
                    "kind": "session",
                    "label": "5h Session",
                    "used_percent": 30.0
                }]
            }
        })
        .to_string(),
    )
    .unwrap();

    let acp_mgr = Arc::new(AntigravityAcpManager::new(AntigravityAcpConfig::new(
        acp_dir.to_path_buf(),
    )));
    acp_mgr
        .add_profile("work", Some("Work Profile"), None)
        .unwrap();
    acp_mgr.select_profile("work").await.unwrap();
    acp_mgr
}

fn build_anthropic_catalog() -> Catalog {
    Catalog::from_snapshot(
        &json!({
            "anthropic": {
                "id": "anthropic",
                "name": "Anthropic",
                "env": ["ANTHROPIC_API_KEY"],
                "models": {
                    "claude-sonnet-4": {
                        "id": "claude-sonnet-4",
                        "type": "chat",
                        "name": "Claude Sonnet 4",
                        "limit": { "context": 200_000, "output": 8192 },
                        "api": {
                            "anthropic-messages": {
                                "base_url": "https://api.anthropic.invalid/v1",
                                "sdk": { "opencodeai": "@opencode/ai/providers/anthropic" }
                            }
                        }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap()
}

fn build_test_app(
    store: Arc<Store>,
    config: ConfigService,
    catalog: Catalog,
    llm: LlmClient,
    acp_mgr: Arc<AntigravityAcpManager>,
    dir: &std::path::Path,
) -> axum::Router {
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 1,
            hostname: None,
            urls: vec![],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        dir.to_path_buf(),
    )
    .with_store(store)
    .with_config(Arc::new(config))
    .with_catalog(Arc::new(catalog))
    .with_llm(Arc::new(SharedLlmClient::new(llm)))
    .with_antigravity_acp(acp_mgr);
    router(state)
}

#[tokio::test]
async fn quotas_attach_per_key_rate_limits_windowed_usage_and_acp_profiles() {
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "model": "anthropic/claude-sonnet-4",
            "providers": { "anthropic": { "name": "Anthropic" } }
        })
        .to_string(),
    )
    .unwrap();
    let config = ConfigService::load(LoadOptions {
        directory: cfg_dir.path().to_path_buf(),
        env: HashMap::new(),
    })
    .unwrap();

    let now = now_millis();
    seed_anthropic_usage(&store, cfg_dir.path(), now).await;

    let llm = LlmClient::new().unwrap();
    record_sample_limits(&llm, now);

    let acp_dir = tempfile::tempdir().unwrap();
    let acp_mgr = setup_acp_manager(acp_dir.path()).await;
    let app = build_test_app(
        Arc::clone(&store),
        config,
        build_anthropic_catalog(),
        llm,
        acp_mgr,
        cfg_dir.path(),
    );

    let (status, body) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let providers = body["data"]["providers"].as_array().unwrap();
    let ant = providers
        .iter()
        .find(|p| p["providerID"] == "anthropic")
        .expect("anthropic quota entry");
    let keys = ant["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0]["credentialID"], "cred_ant_1");
    assert_eq!(keys[0]["source"], "credential");
    assert_eq!(keys[0]["rateLimit"]["requestsRemaining"], 88);
    assert_eq!(keys[0]["localUsage"]["fiveHours"]["steps"], 1);
    assert_eq!(keys[1]["credentialID"], "cred_ant_2");
    assert_eq!(keys[1]["rateLimit"]["requestsRemaining"], 14);
    assert_eq!(keys[1]["localUsage"]["allTime"]["totalTokens"], 400);

    let acp_entry = providers
        .iter()
        .find(|p| p["providerID"] == "antigravity-acp")
        .expect("antigravity-acp quota entry");
    let acp_keys = acp_entry["keys"].as_array().unwrap();
    assert_eq!(acp_keys.len(), 2, "{acp_entry}");
    assert_eq!(acp_keys[0]["credentialID"], "work");
    assert_eq!(acp_keys[0]["active"], true);
    assert_eq!(acp_keys[0]["source"], "acp");
    assert!(
        (acp_keys[0]["windows"][0]["remainingPercent"]
            .as_f64()
            .unwrap()
            - 70.0)
            .abs()
            < 1e-6
    );

    // Connect an ad-hoc provider key (`custom_x`) then verify adding a 2nd key as backup (`active: false`) works.
    store
        .create_credential(NewCredential {
            id: Some("cred_cx_1".to_owned()),
            integration_id: "custom_x".to_owned(),
            label: Some("Primary X".to_owned()),
            value: json!({ "type": "key", "key": "sk-x-1" }),
            active: Some(true),
        })
        .await
        .unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/integration/custom_x/connect/key",
        Some(json!({ "key": "sk-x-2", "label": "Backup X", "active": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let pool = store.credential_pool("custom_x").await.unwrap();
    assert_eq!(pool.len(), 2);
    assert_eq!(pool[0].id, "cred_cx_1");
    assert!(pool[0].active);
    assert_eq!(pool[1].label, "Backup X");
    assert!(!pool[1].active);
}
