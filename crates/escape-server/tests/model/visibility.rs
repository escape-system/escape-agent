use std::collections::HashMap;
use std::sync::Arc;

use axum::http::StatusCode;
use escape_config::{ConfigService, LoadOptions};
use escape_llm::Catalog;
use escape_server::{AppState, router};
use escape_store::{NewCredential, Store};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::support::call;

#[tokio::test]
async fn google_oauth_credential_is_hidden_without_antigravity_attachment() {
    let config_dir = tempfile::tempdir().unwrap();
    let home = config_dir.path().to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home);
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        config_dir.path().join("xdg").to_string_lossy().into_owned(),
    );
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());
    let config = Arc::new(
        ConfigService::load(LoadOptions {
            directory: config_dir.path().to_path_buf(),
            env,
        })
        .unwrap(),
    );

    let store = Store::open_memory().await.unwrap();
    store
        .create_credential(NewCredential {
            id: Some("cred_google_oauth".to_owned()),
            integration_id: "google".to_owned(),
            label: Some("Consumer OAuth".to_owned()),
            value: json!({ "type": "oauth", "access": "ya29.consumer" }),
            active: Some(true),
        })
        .await
        .unwrap();

    let snapshot = json!({
        "google": {
            "id": "google",
            "name": "Google",
            "models": {
                "gemini-3.1-pro-preview": {
                    "id": "gemini-3.1-pro-preview",
                    "type": "chat",
                    "name": "Gemini 3.1 Pro Preview",
                    "release_date": "2026-01-01",
                    "modalities": {"input": ["text"], "output": ["text"]},
                    "capabilities": {"tools": {"supported": true}},
                    "limit": {"context": 1_000_000, "output": 65_536},
                    "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/google"}}}
                }
            }
        }
    });
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        config_dir.path().to_path_buf(),
    )
    .with_store(Arc::new(store))
    .with_config(config)
    .with_catalog(Arc::new(
        Catalog::from_snapshot(&snapshot.to_string()).unwrap(),
    ));
    let app = router(state);

    for path in ["/api/model", "/api/provider"] {
        let (status, body) = call(&app, path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body:?}");
        let entries = body.unwrap()["data"].as_array().unwrap().clone();
        assert!(
            entries
                .iter()
                .all(|item| item["providerID"] != "google" && item["id"] != "google"),
            "consumer OAuth google without Antigravity must be omitted from {path}: {entries:?}"
        );
    }

    let (status, body) = call(&app, "/api/models/registry").await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let models = body.unwrap()["data"]["models"].as_array().unwrap().clone();
    assert!(
        models.iter().all(|item| item["providerID"] != "google"),
        "consumer OAuth google without Antigravity must be omitted from registry: {models:?}"
    );
}
