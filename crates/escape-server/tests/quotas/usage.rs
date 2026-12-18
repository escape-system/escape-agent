use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::Catalog;
use escape_server::{AppState, router};
use escape_store::{NewCredential, NewMessage, NewSession, Store};
use escape_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::json;

use crate::support::{call, find_provider};

#[tokio::test]
async fn quotas_usage_does_not_double_count_reasoning_or_mislabel_google_without_ag() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("escape.json"),
        json!({ "providers": { "google": { "name": "Google" } } }).to_string(),
    )
    .unwrap();
    let config = ConfigService::load(LoadOptions {
        directory: dir.path().to_path_buf(),
        env: HashMap::new(),
    })
    .unwrap();
    let store = seed_google_reasoning_store(dir.path()).await;
    let catalog = google_catalog();
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 1,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec![],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        dir.path().to_path_buf(),
    )
    .with_store(store)
    .with_config(Arc::new(config))
    .with_catalog(Arc::new(catalog));
    let app = router(state);

    let (status, resp) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{resp:?}");
    let body = resp.unwrap();
    let google = find_provider(&body, "google");
    assert_ne!(
        google["providerName"], "Google Antigravity",
        "must not mislabel google as Google Antigravity when antigravity service is absent: {google}"
    );
    assert_eq!(
        google["localUsage"]["allTime"]["totalTokens"], 160,
        "reasoning tokens inside output must not be double-counted: {google}"
    );
}

pub(crate) async fn seed_google_reasoning_store(dir: &std::path::Path) -> Arc<Store> {
    let store = Arc::new(Store::open_memory().await.unwrap());
    let now = now_millis();
    store
        .create_credential(NewCredential {
            id: Some("cred_google_adc_like".to_owned()),
            integration_id: "google".to_owned(),
            label: Some("Google ADC".to_owned()),
            value: json!({ "type": "external", "methodID": "vertex-adc" }),
            active: Some(true),
        })
        .await
        .unwrap();
    store
        .create_session(NewSession {
            id: "ses_reas".to_owned(),
            parent_id: None,
            project_id: "prj_reas".to_owned(),
            directory: dir.to_string_lossy().into_owned(),
            title: Some("reasoning".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({ "providerID": "google", "id": "gemini-2.5-pro" })),
            metadata: None,
            permissions: None,
            time_created: now - 10_000,
        })
        .await
        .unwrap();
    store
        .append_message(NewMessage {
            id: "msg_reas_1".to_owned(),
            session_id: "ses_reas".to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": { "providerID": "google", "id": "gemini-2.5-pro" },
                "tokens": { "input": 100, "output": 60, "reasoning": 20, "cache": { "read": 0, "write": 0 } },
                "cost": 0.1,
                "time": { "created": now - 1_000 }
            }),
            time_created: now - 1_000,
        })
        .await
        .unwrap();
    store
}

pub(crate) fn google_catalog() -> Catalog {
    Catalog::from_snapshot(
        &json!({
            "google": {
                "id": "google",
                "name": "Google",
                "env": ["GEMINI_API_KEY"],
                "models": {
                    "gemini-2.5-pro": {
                        "id": "gemini-2.5-pro",
                        "limit": { "context": 1_000_000, "output": 65_536 },
                        "api": {
                            "chat-completions": {
                                "base_url": "https://generativelanguage.googleapis.com",
                                "sdk": { "opencodeai": "@opencode/ai/google" }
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
