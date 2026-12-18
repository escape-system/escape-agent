use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::{AUTHORIZATION, HeaderMap};
use axum::http::{Method, Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use escape_config::{ConfigService, LoadOptions};
use escape_llm::Catalog;
use escape_server::AppState;
use escape_store::{NewMessage, NewSession, Store};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

pub(crate) const FIXTURE: &str = r#"{
  "test": {
    "id": "test", "name": "Test Provider",
    "models": {
      "alpha": {
        "id": "alpha", "type": "chat", "name": "Alpha",
        "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      },
      "beta": {
        "id": "beta", "type": "chat", "name": "Beta",
        "release_date": "2025-02-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 8000, "output": 2000},
        "cost": {"text": {"input": {"price": 3}, "output": {"price": 4}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      }
    }
  }
}"#;

pub(crate) struct Harness {
    _db: tempfile::TempDir,
    _config: tempfile::TempDir,
    pub(crate) global_file: std::path::PathBuf,
    pub(crate) state: AppState,
}

fn info() -> ServerInfo {
    ServerInfo {
        version: "0.0.0-test".to_owned(),
        pid: 4242,
        hostname: Some("127.0.0.1".to_owned()),
        urls: vec!["http://127.0.0.1:4096".to_owned()],
        paths: ServerPaths {
            tmp: std::env::temp_dir().to_string_lossy().into_owned(),
        },
        capabilities: None,
    }
}

/// Build a harness over an arbitrary catalog snapshot and provider document.
///
/// `provider_id`/`provider_name` name the single configured provider the
/// snapshot carries, so the catalog overlay and the config document agree.
async fn harness_with(
    snapshot: &str,
    provider_id: &str,
    provider_name: &str,
    models_config: Value,
    password: Option<&str>,
) -> Harness {
    let db = tempfile::tempdir().unwrap();
    let store = Store::open(db.path().join("data.sqlite")).await.unwrap();

    let config_dir = tempfile::tempdir().unwrap();
    let xdg = config_dir.path().join("xdg");
    let document = json!({
        "providers": {provider_id: {"name": provider_name}},
        "models": models_config,
    });
    let mut env = HashMap::new();
    env.insert(
        "HOME".to_owned(),
        config_dir.path().to_string_lossy().into_owned(),
    );
    env.insert(
        "USERPROFILE".to_owned(),
        config_dir.path().to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        xdg.to_string_lossy().into_owned(),
    );
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), document.to_string());
    let config = Arc::new(
        ConfigService::load(LoadOptions {
            directory: config_dir.path().to_path_buf(),
            env,
        })
        .unwrap(),
    );
    let providers = config
        .merged()
        .get("providers")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let catalog = Arc::new(Catalog::from_snapshot_with_config(snapshot, &providers).unwrap());

    let state = AppState::new(
        info(),
        password.map(str::to_owned),
        config_dir.path().to_path_buf(),
    )
    .with_store(Arc::new(store))
    .with_config(config)
    .with_catalog(catalog)
    .without_web_dist();

    Harness {
        global_file: xdg.join("escape-agent").join("escape.jsonc"),
        _db: db,
        _config: config_dir,
        state,
    }
}

/// The standard two-model harness (`FIXTURE`, provider `test`).
pub(crate) async fn harness(models_config: Value, password: Option<&str>) -> Harness {
    harness_with(FIXTURE, "test", "Test Provider", models_config, password).await
}

/// A catalog snapshot with `count` synthetic models under one provider.
///
/// The registry size budget (`docs/15-performance.md`: < 200 KB for 700 models)
/// needs a body that is actually large, so the size test builds one rather than
/// asserting against the two-model `FIXTURE`.
fn large_fixture(count: usize) -> String {
    let mut models = serde_json::Map::new();
    for index in 0..count {
        let id = format!("model-{index:03}");
        models.insert(
            id.clone(),
            json!({
                "id": id,
                "type": "chat",
                "name": format!("Synthetic Model {index:03}"),
                "release_date": "2025-01-02",
                "modalities": {"input": ["text"], "output": ["text"]},
                "capabilities": {"tools": {"supported": true}},
                "limit": {"context": 200_000, "output": 32_000},
                "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
                "api": {"chat-completions": {
                    "base_url": "http://unused.invalid",
                    "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
                }}
            }),
        );
    }
    json!({"bulk": {"id": "bulk", "name": "Bulk Provider", "models": models}}).to_string()
}

/// `harness` with a synthetic `count`-model catalog instead of [`FIXTURE`].
pub(crate) async fn large_harness(count: usize, models_config: Value) -> Harness {
    harness_with(
        &large_fixture(count),
        "bulk",
        "Bulk Provider",
        models_config,
        None,
    )
    .await
}

pub(crate) async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(AUTHORIZATION, format!("Basic {token}"));
    }
    let request = match body {
        Some(value) => builder
            .header("content-type", "application/json")
            .body(Body::from(value.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, headers, value)
}

pub(crate) fn authenticate(password: &str) -> String {
    BASE64.encode(format!("escape:{password}"))
}

/// The registry row for `id`, when present.
pub(crate) fn row<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["data"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == id)
        .unwrap_or_else(|| panic!("model {id} missing from registry: {body}"))
}

pub(crate) async fn seed(store: &Store, session_id: &str, messages: &[(String, Value)]) {
    store
        .create_session(NewSession {
            id: session_id.to_owned(),
            parent_id: None,
            project_id: "prj_models".to_owned(),
            directory: std::env::temp_dir().to_string_lossy().into_owned(),
            title: Some("models control plane".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .unwrap();
    for (id, data) in messages {
        store
            .append_message(NewMessage {
                id: id.clone(),
                session_id: session_id.to_owned(),
                kind: data["type"].as_str().unwrap_or("assistant").to_owned(),
                data: data.clone(),
                time_created: escape_types::now_millis(),
            })
            .await
            .unwrap();
    }
}
