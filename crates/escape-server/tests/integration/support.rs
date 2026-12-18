use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::Catalog;
use escape_mcp::McpConfig;
use escape_server::AppState;
use escape_server::data::mcp::McpManager;
use escape_store::Store;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

pub(crate) struct Harness {
    _db: tempfile::TempDir,
    _config: tempfile::TempDir,
    pub(crate) state: AppState,
}

pub(crate) async fn harness() -> Harness {
    let db = tempfile::tempdir().unwrap();
    let store = Store::open(db.path().join("data.sqlite")).await.unwrap();

    let config_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        config_dir.path().join("escape.json"),
        r#"{
            "model": "test/model",
            "providers": {
                "test": {"name": "Test Provider", "env": ["ESCAPE_TEST_PROVIDER_KEY"]},
                "off": {"name": "Off Provider", "disabled": true}
            }
        }"#,
    )
    .unwrap();
    let home = config_dir.path().to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home.clone());
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        config_dir.path().join("xdg").to_string_lossy().into_owned(),
    );
    // Shadow ambient inline config; whitespace is ignored by the loader.
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());
    let config = ConfigService::load(LoadOptions {
        directory: config_dir.path().to_path_buf(),
        env,
    })
    .unwrap();

    let mcp = McpConfig::from_value(&json!({
        "servers": {
            "demo": {"type": "remote", "url": "https://mcp.invalid/mcp"},
            "plain": {"type": "local", "command": ["definitely-not-spawned-mcp"]}
        }
    }))
    .unwrap();

    // Providers the catalog knows; `test` is also configured, so its row must
    // take the configured name and env list, while `catalog-only` is unconfigured.
    // Each model needs a resolvable `api` route or `Catalog::from_snapshot`
    // drops the provider.
    let catalog = Catalog::from_snapshot(
        r#"{
            "test": {
                "name": "Snapshot Test",
                "env": ["ESCAPE_TEST_SNAPSHOT_KEY"],
                "models": {
                    "snapshot": {
                        "id": "snapshot",
                        "api": {
                            "chat-completions": {
                                "base_url": "https://mock.invalid/v1",
                                "sdk": {"opencodeai": "@opencode/ai/providers/snapshot/chat"}
                            }
                        }
                    }
                }
            },
            "catalog-only": {
                "name": "Catalog Only",
                "env": ["ESCAPE_TEST_CATALOG_ONLY_KEY_UNSET"],
                "models": {
                    "mock": {
                        "id": "mock",
                        "api": {
                            "chat-completions": {
                                "base_url": "https://mock.invalid/v1",
                                "sdk": {"opencodeai": "@opencode/ai/providers/mock/chat"}
                            }
                        }
                    }
                }
            }
        }"#,
    )
    .unwrap();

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
    .with_config(Arc::new(config))
    .with_catalog(Arc::new(catalog))
    .with_mcp(Arc::new(McpManager::new(mcp, std::env::temp_dir())));

    Harness {
        _db: db,
        _config: config_dir,
        state,
    }
}

pub(crate) async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<Value>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    (status, value)
}

pub(crate) async fn credentials(app: &axum::Router) -> Vec<Value> {
    let (status, body) = call(app, Method::GET, "/api/credential", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    body.unwrap()["data"].as_array().unwrap().clone()
}

/// The derived integration id of the remote MCP server named `demo`.
pub(crate) async fn demo_integration_id(app: &axum::Router) -> String {
    let (status, body) = call(app, Method::GET, "/api/integration", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    let rows = body["data"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["metadata"]["source"] == "mcp")
        .expect("remote MCP integration row");
    row["id"].as_str().unwrap().to_owned()
}

/// Provider ids in a `/api/provider` response.
pub(crate) fn provider_ids(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|provider| provider["id"].as_str().map(str::to_owned))
        .collect()
}
