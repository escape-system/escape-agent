use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use oc_config::{ConfigService, LoadOptions};
use oc_llm::Catalog;
use oc_server::AppState;
use oc_store::{NewCredential, Store};
use oc_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

const FIXTURE: &str = r#"{
  "test": {
    "id": "test",
    "name": "Test Provider",
    "env": ["TEST_API_KEY"],
    "models": {
      "alpha": {
        "id": "alpha", "type": "chat", "name": "Alpha",
        "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "temperature": true},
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
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 1}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      },
      "pic": {
        "id": "pic", "type": "image", "name": "Pic",
        "release_date": "2025-03-02",
        "modalities": {"input": ["text"], "output": ["image"]},
        "capabilities": {"tools": {"supported": false}},
        "limit": {"context": 1000, "output": 1000},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai/images"}}}
      }
    }
  },
  "other": {
    "id": "other",
    "name": "Other Provider",
    "models": {
      "gamma": {
        "id": "gamma", "type": "chat", "name": "Gamma",
        "release_date": "2025-04-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 4000, "output": 1000},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      }
    }
  },
  "third": {
    "id": "third",
    "name": "Third Provider",
    "env": ["PATH", "HOME", "USERPROFILE", "SystemRoot"],
    "models": {
      "delta": {
        "id": "delta", "type": "chat", "name": "Delta",
        "release_date": "2025-05-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 2000, "output": 500},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      }
    }
  }
}"#;

pub(crate) struct Harness {
    _db: tempfile::TempDir,
    _config: tempfile::TempDir,
    pub(crate) state: AppState,
}

pub(crate) async fn harness(model: Option<&str>, catalog: bool) -> Harness {
    let db = tempfile::tempdir().unwrap();
    let store = Store::open(db.path().join("data.sqlite")).await.unwrap();
    store
        .create_credential(NewCredential {
            id: Some("cred_other".to_owned()),
            integration_id: "other".to_owned(),
            label: None,
            value: json!({"type": "key", "key": "sk-other"}),
            active: Some(true),
        })
        .await
        .unwrap();

    let config_dir = tempfile::tempdir().unwrap();
    let mut document = json!({
        "providers": {
            "test": {"name": "Test Provider", "env": ["TEST_API_KEY"]},
            "off": {
                "name": "Off Provider",
                "disabled": true,
                "package": "@ai-sdk/openai-compatible",
                "settings": {"baseURL": "http://off.invalid"},
                "models": {
                    "omega": {
                        "name": "Omega",
                        "type": "chat",
                        "limit": {"context": 1024, "output": 128}
                    }
                }
            }
        }
    });
    if let Some(reference) = model {
        document["model"] = json!(reference);
    }
    std::fs::write(
        config_dir.path().join("opencode.json"),
        document.to_string(),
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
    env.insert("OPENCODE_CONFIG_CONTENT".to_owned(), " ".to_owned());
    let config = Arc::new(
        ConfigService::load(LoadOptions {
            directory: config_dir.path().to_path_buf(),
            env,
        })
        .unwrap(),
    );

    let mut state = AppState::new(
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
    .with_config(Arc::clone(&config));
    if catalog {
        let providers = config
            .merged()
            .get("providers")
            .cloned()
            .unwrap_or_else(|| json!({}));
        state = state.with_catalog(Arc::new(
            Catalog::from_snapshot_with_config(FIXTURE, &providers).unwrap(),
        ));
    }

    Harness {
        _db: db,
        _config: config_dir,
        state,
    }
}

pub(crate) async fn call(app: &axum::Router, uri: &str) -> (StatusCode, Option<Value>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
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

pub(crate) fn ids(rows: &[Value], key: &str) -> BTreeSet<String> {
    rows.iter()
        .filter_map(|row| row[key].as_str())
        .map(str::to_owned)
        .collect()
}
