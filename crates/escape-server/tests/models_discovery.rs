//! Model discovery end-to-end: a newly published upstream model becomes
//! visible in `GET /api/model` without a manual overlay or a `models.chain`
//! entry, and a failed upstream poll leaves the catalog untouched.
//!
//! Offline: the upstream discovery endpoint is a fake axum server bound to
//! port 0, the store is in-memory, and every request goes through the real
//! router.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::any;
use escape_config::{ConfigService, LoadOptions};
use escape_llm::catalog::refresh;
use escape_llm::{Catalog, CatalogCell};
use escape_server::data::model::apply_discovery_targets;
use escape_server::{AppState, router};
use escape_store::{NewCredential, Store};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

/// v2 catalog snapshot: provider `openrouter` (no `package`) whose only model
/// speaks chat-completions via `@ai-sdk/openai-compatible`. The
/// `meta/muse-ember-1.1:free` model the fake upstream publishes is absent.
const OPENROUTER_SNAPSHOT: &str = r#"{
  "openrouter": {
    "id": "openrouter", "name": "OpenRouter",
    "models": {
      "meta/muse-ember-0.9": {
        "id": "meta/muse-ember-0.9", "type": "chat", "name": "Muse Ember 0.9",
        "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      }
    }
  }
}"#;

/// v2 catalog snapshot: provider `opencode` whose only model speaks the
/// responses protocol via the `@opencode/ai/providers/openai` SDK alias.
const ESCAPE_SNAPSHOT: &str = r#"{
  "opencode": {
    "id": "opencode", "name": "Opencode",
    "models": {
      "muse-ember-1.1-free": {
        "id": "muse-ember-1.1-free", "type": "chat", "name": "Muse Ember 1.1 (free)",
        "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}},
        "api": {"responses": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@opencode/ai/providers/openai"}}}
      }
    }
  }
}"#;

/// Fake upstream: answers every request with the same status and body
/// (the `start_mock_upstream` pattern from `antigravity.rs`, port 0 bind).
async fn start_fake_upstream(status: StatusCode, body: &'static str) -> String {
    let app = Router::new().fallback(any(move || async move {
        Response::builder()
            .status(status)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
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

/// Load a `ConfigService` from `dir` with an isolated HOME/XDG so the
/// `PUT /api/config/models` writer lands in the temp tree, never the real
/// global config (the `models_control_plane.rs` harness pattern).
fn load_config(dir: &Path) -> Arc<ConfigService> {
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), dir.to_string_lossy().into_owned());
    env.insert("USERPROFILE".to_owned(), dir.to_string_lossy().into_owned());
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        dir.join("xdg").to_string_lossy().into_owned(),
    );
    Arc::new(
        ConfigService::load(LoadOptions {
            directory: dir.to_path_buf(),
            env,
        })
        .unwrap(),
    )
}

fn test_state(
    store: Arc<Store>,
    config: Arc<ConfigService>,
    catalog: Catalog,
    dir: &Path,
) -> AppState {
    AppState::new(info(), None, dir.to_path_buf())
        .with_store(store)
        .with_config(config)
        .with_catalog_cell(Arc::new(CatalogCell::new(catalog)))
        .without_web_dist()
}

/// One request through the real router (no auth: password is `None`).
async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(body).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 21).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

/// Whether `GET /api/model`'s `data` rows carry this provider/id pair.
fn model_visible(body: &Value, provider_id: &str, id: &str) -> bool {
    body["data"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row["providerID"] == provider_id && row["id"] == id)
    })
}

#[tokio::test]
async fn new_model_is_visible_without_overlay_or_chain() {
    let fake_origin = start_fake_upstream(
        StatusCode::OK,
        r#"{"object":"list","data":[{"id":"meta/muse-ember-1.1:free","name":"Muse Ember 1.1 (free)"}]}"#,
    )
    .await;

    let cfg_dir = tempfile::tempdir().unwrap();
    // No `models` block, no manual overlay: only the provider settings that
    // make the provider reachable for discovery.
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "providers": {
                "openrouter": {
                    "settings": {"baseURL": fake_origin, "apiKey": "test-key"}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = load_config(cfg_dir.path());

    let mut catalog = Catalog::from_snapshot(OPENROUTER_SNAPSHOT).unwrap();
    let reports = apply_discovery_targets(&mut catalog, &[], Some(config.as_ref()), false).await;
    assert!(
        reports
            .iter()
            .any(|report| report.provider_id == "openrouter"
                && report.error.is_none()
                && report.added >= 1),
        "discovery must add the published model: {reports:?}"
    );

    let state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        config,
        catalog,
        cfg_dir.path(),
    );
    let app = router(state);

    // (a) The discovered model is visible with no overlay and no chain entry.
    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        model_visible(&body, "openrouter", "meta/muse-ember-1.1:free"),
        "discovered model must be in GET /api/model: {body}"
    );

    // (b) It can be put on the chain right away (no unknown-ref 400).
    let (status, body) = call(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"chain": ["openrouter/meta/muse-ember-1.1:free"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn opencode_subscription_alias_makes_the_feed_row_visible() {
    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(cfg_dir.path().join("escape.json"), "{}").unwrap();
    let config = load_config(cfg_dir.path());

    let store = Arc::new(Store::open_memory().await.unwrap());
    let created = store
        .create_credential(NewCredential {
            id: None,
            integration_id: "opencode-go".to_owned(),
            label: None,
            value: json!({"type": "key", "key": "test-key"}),
            active: Some(true),
        })
        .await
        .unwrap();
    let credential_id = created["id"].as_str().expect("credential id").to_owned();
    store.activate_credential(&credential_id).await.unwrap();

    // No discovery call: the row comes from the feed/cache snapshot, and the
    // `opencode-go` subscription credential is what makes the
    // `api.responses` alias row available.
    let catalog = Catalog::from_snapshot(ESCAPE_SNAPSHOT).unwrap();
    let state = test_state(store, config, catalog, cfg_dir.path());
    let app = router(state);

    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        model_visible(&body, "opencode", "muse-ember-1.1-free"),
        "feed row must be visible for the opencode-go subscriber: {body}"
    );

    let (status, body) = call(&app, Method::GET, "/api/provider/opencode", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Live-bug regression: the picker groups by `providerID`, and a
/// `muse-ember-1.1-free` row published only under the `opencode` feed
/// provider lands in the "`OpenCode`" group, never "`OpenCode` Go". The
/// previous alias test above only asserted the `opencode` row was visible
/// somewhere in `GET /api/model` — the exact gap the screenshot exposed.
/// This test starts from the exact live shape (feed row under `opencode`
/// with the Zen inference route, Go membership list without ember, an
/// active `opencode-go` credential) and asserts the payload carries the
/// row under `opencode-go`.
const ESCAPE_FEED_SNAPSHOT: &str = r#"{
  "opencode": {
    "id": "opencode", "name": "OpenCode",
    "models": {
      "muse-ember-1.1-free": {
        "id": "muse-ember-1.1-free", "type": "chat", "name": "Muse Ember 1.1 Free",
        "release_date": "2026-12-08",
        "modalities": {"input": ["text", "image", "video", "pdf"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true, "effort": ["minimal", "low", "medium", "high", "xhigh", "max"]}},
        "limit": {"context": 1048576, "output": 270000},
        "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}},
        "api": {"responses": {"base_url": "https://opencode.ai/inference/openai/v1", "sdk": {"aisdk": "@ai-sdk/openai"}}}
      },
      "muse-ember-1.0": {
        "id": "muse-ember-1.0", "type": "chat", "name": "Muse Ember 1.0",
        "release_date": "2026-11-09",
        "modalities": {"input": ["text", "image"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 1048576, "output": 270000},
        "cost": {"text": {"input": {"price": 0.1}, "output": {"price": 0.5}}},
        "api": {"responses": {"base_url": "https://opencode.ai/inference/openai/v1", "sdk": {"aisdk": "@ai-sdk/openai"}}}
      }
    }
  },
  "opencode-go": {
    "id": "opencode-go", "name": "OpenCode Go",
    "models": {
      "muse-spark-1.2-contributor": {
        "id": "muse-spark-1.2-contributor", "type": "chat", "name": "Muse Spark 1.2 Contributor",
        "release_date": "2026-08-05",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 1048576, "output": 131072},
        "cost": {"text": {"input": {"price": 0.1}, "output": {"price": 0.2}}},
        "api": {"responses": {"base_url": "https://opencode.ai/inference/go/openai/v1", "sdk": {"aisdk": "@ai-sdk/openai"}}}
      }
    }
  }
}"#;

/// Go-list body in the real upstream shape: Spark contributors present,
/// ember absent (the state at the time of the screenshot).
const GO_LIST_WITHOUT_EMBER: &str = r#"{
  "object": "list",
  "data": [
    {
      "id": "muse-spark-1.2-contributor", "type": "chat", "name": "Muse Spark 1.2 Contributor",
      "modalities": {"input": ["text"], "output": ["text"]},
      "capabilities": {"tools": {"supported": true}},
      "limit": {"context": 1048576, "output": 131072},
      "cost": {"text": {"input": {"price": 0.1}, "output": {"price": 0.2}}},
      "api": {"responses": {"base_url": "https://opencode.ai/inference/go/openai/v1", "sdk": {"aisdk": "@ai-sdk/openai"}}}
    },
    {
      "id": "muse-spark-1.3-contributor", "type": "chat", "name": "Muse Spark 1.3 Contributor",
      "modalities": {"input": ["text"], "output": ["text"]},
      "capabilities": {"tools": {"supported": true}},
      "limit": {"context": 1048576, "output": 131072},
      "cost": {"text": {"input": {"price": 0.1}, "output": {"price": 0.2}}},
      "api": {"responses": {"base_url": "https://opencode.ai/inference/go/openai/v1", "sdk": {"aisdk": "@ai-sdk/openai"}}}
    }
  ]
}"#;

#[tokio::test]
async fn opencode_go_group_contains_the_bridged_muse_ember_row() {
    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(cfg_dir.path().join("escape.json"), "{}").unwrap();
    let config = load_config(cfg_dir.path());

    let store = Arc::new(Store::open_memory().await.unwrap());
    let created = store
        .create_credential(NewCredential {
            id: None,
            integration_id: "opencode-go".to_owned(),
            label: None,
            value: json!({"type": "key", "key": "test-key"}),
            active: Some(true),
        })
        .await
        .unwrap();
    let credential_id = created["id"].as_str().expect("credential id").to_owned();
    store.activate_credential(&credential_id).await.unwrap();

    // Feed + Go membership applied exactly as the boot/refresh path does:
    // the Go list is authoritative for `opencode-go` membership, and the
    // feed bridge re-homes the explicitly listed free ember row.
    let mut catalog = Catalog::from_snapshot(ESCAPE_FEED_SNAPSHOT).unwrap();
    let go_models = refresh::parse_provider_models(GO_LIST_WITHOUT_EMBER, "opencode-go").unwrap();
    refresh::apply_provider_models(&mut catalog, "opencode-go", go_models);

    let state = test_state(store, config, catalog, cfg_dir.path());
    let app = router(state);

    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        model_visible(&body, "opencode-go", "muse-ember-1.1-free"),
        "muse-ember-1.1-free must be in the OpenCode Go group: {body}"
    );
    // Negative control inside the same payload: the paid, unlisted sibling
    // is never pressed into OpenCode Go.
    assert!(
        !model_visible(&body, "opencode-go", "muse-ember-1.0"),
        "unlisted paid row must stay out of OpenCode Go: {body}"
    );
    // And the Go-list rows themselves survive the membership prune.
    assert!(model_visible(
        &body,
        "opencode-go",
        "muse-spark-1.3-contributor"
    ));

    let (status, body) = call(&app, Method::GET, "/api/provider/opencode-go", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_failed_upstream_leaves_the_catalog_unchanged() {
    let fake_origin =
        start_fake_upstream(StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"boom"}"#).await;

    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "providers": {
                "openrouter": {
                    "settings": {"baseURL": fake_origin, "apiKey": "test-key"}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = load_config(cfg_dir.path());

    let mut catalog = Catalog::from_snapshot(OPENROUTER_SNAPSHOT).unwrap();
    let before = catalog.models().len();

    let reports = apply_discovery_targets(&mut catalog, &[], Some(config.as_ref()), false).await;
    assert!(
        reports.iter().any(|report| report.error.is_some()),
        "a 500 upstream must surface as a report error: {reports:?}"
    );
    assert_eq!(
        catalog.models().len(),
        before,
        "a failed poll must not change the catalog"
    );

    let state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        config,
        catalog,
        cfg_dir.path(),
    );
    let app = router(state);
    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

const CUSTOM_OPENAI_SNAPSHOT: &str = r#"{
  "custom": {
    "id": "custom", "name": "Custom OpenAI",
    "models": {
      "base-model": {
        "id": "base-model", "type": "chat", "name": "Base Model",
        "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid/v1", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      }
    }
  }
}"#;

async fn start_recording_models_server(
    status: StatusCode,
    delay: std::time::Duration,
    body: &'static str,
) -> (
    String,
    Arc<tokio::sync::Mutex<Vec<(String, Option<String>)>>>,
) {
    let seen = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let app = Router::new().fallback(any(move |req: Request<Body>| {
        let seen = Arc::clone(&seen_clone);
        async move {
            let path = req.uri().path().to_owned();
            let auth = req
                .headers()
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            seen.lock().await.push((path, auth));
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Response::builder()
                .status(status)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap()
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

async fn wait_for_refreshed_event(
    rx: &mut tokio::sync::broadcast::Receiver<Arc<escape_types::EventEnvelope>>,
) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(event) if event.kind == "models-dev.refreshed" => return,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(err) => panic!("event bus closed before models-dev.refreshed: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for models-dev.refreshed event");
}

#[tokio::test]
async fn connect_key_triggers_non_blocking_background_discovery() {
    let delay = std::time::Duration::from_millis(250);
    let (fake_origin, seen) = start_recording_models_server(
        StatusCode::OK,
        delay,
        r#"{"object":"list","data":[{"id":"k3.2-flash","name":"K3.2 Flash"}]}"#,
    )
    .await;

    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "providers": {
                "custom": {
                    "settings": {"baseURL": format!("{fake_origin}/v1")}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = load_config(cfg_dir.path());
    let catalog = Catalog::from_snapshot(CUSTOM_OPENAI_SNAPSHOT).unwrap();
    let state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        config,
        catalog,
        cfg_dir.path(),
    );
    let mut events = state.bus().subscribe();
    let app = router(state);

    let started = std::time::Instant::now();
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/custom/connect/key",
        Some(json!({"key": "sk-connect-test"})),
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(
        elapsed < delay,
        "connect_key must return 204 without blocking on discovery (elapsed {elapsed:?}, delay {delay:?})"
    );

    wait_for_refreshed_event(&mut events).await;

    let recorded = seen.lock().await.clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].0, "/v1/models");
    assert_eq!(recorded[0].1.as_deref(), Some("Bearer sk-connect-test"));

    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        model_visible(&body, "custom", "k3.2-flash"),
        "discovered model must become visible after connect_key: {body}"
    );
}

#[tokio::test]
async fn activate_credential_triggers_discovery_and_failure_keeps_204() {
    let (fake_origin, seen) = start_recording_models_server(
        StatusCode::OK,
        std::time::Duration::from_millis(200),
        r#"{"object":"list","data":[{"id":"k3.2-flash","name":"K3.2 Flash"}]}"#,
    )
    .await;

    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "providers": {
                "custom": {
                    "settings": {"baseURL": format!("{fake_origin}/v1")}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = load_config(cfg_dir.path());
    let catalog = Catalog::from_snapshot(CUSTOM_OPENAI_SNAPSHOT).unwrap();
    let state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        config,
        catalog,
        cfg_dir.path(),
    );
    let mut events = state.bus().subscribe();
    let app = router(state);

    for (id, key, activate) in [("cred_one", "sk-one", true), ("cred_two", "sk-two", false)] {
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/credential",
            Some(json!({
                "id": id,
                "integrationID": "custom",
                "value": {"type": "key", "key": key},
                "activate": activate
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert!(
        seen.lock().await.is_empty(),
        "creating credentials without activate endpoint must not run discovery"
    );

    let started = std::time::Instant::now();
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/credential/cred_two/activate",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(started.elapsed() < std::time::Duration::from_millis(200));

    wait_for_refreshed_event(&mut events).await;
    let recorded = seen.lock().await.clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].1.as_deref(), Some("Bearer sk-two"));

    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(model_visible(&body, "custom", "k3.2-flash"));

    // Failing discovery server must still return 204 immediately and emit no refresh.
    let (fail_origin, _) = start_recording_models_server(
        StatusCode::INTERNAL_SERVER_ERROR,
        std::time::Duration::from_millis(200),
        r#"{"error":"boom"}"#,
    )
    .await;
    let fail_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        fail_dir.path().join("escape.json"),
        json!({
            "providers": {
                "custom": {
                    "settings": {"baseURL": format!("{fail_origin}/v1")}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let fail_state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        load_config(fail_dir.path()),
        Catalog::from_snapshot(CUSTOM_OPENAI_SNAPSHOT).unwrap(),
        fail_dir.path(),
    );
    let mut fail_events = fail_state.bus().subscribe();
    let fail_app = router(fail_state);
    let started = std::time::Instant::now();
    let (status, _) = call(
        &fail_app,
        Method::POST,
        "/api/integration/custom/connect/key",
        Some(json!({"key": "sk-fail"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(started.elapsed() < std::time::Duration::from_millis(200));
    let unexpected = tokio::time::timeout(std::time::Duration::from_millis(400), async {
        loop {
            match fail_events.recv().await {
                Ok(event) if event.kind == "models-dev.refreshed" => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    })
    .await;
    assert!(
        unexpected.is_err(),
        "failed discovery must not publish models-dev.refreshed"
    );
}
