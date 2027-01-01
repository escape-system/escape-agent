use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE};
use axum::http::{Method, Request, StatusCode};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{
    Catalog, CatalogCell, LlmClient, LlmError, LlmEvent, LlmRequest, LlmStream, SharedLlmClient,
    Usage,
};
use escape_runtime::{
    AUTOMATION_COMMAND_PROMPT, AutomationService, ModelClient, Runtime, RuntimeConfig,
};
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::{MessageQuery, NewSession, Order, Store};
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths, now_millis};
use futures_util::future::BoxFuture;
use futures_util::stream;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const SESSION: &str = "ses_auto_main";
const SESSION_OTHER: &str = "ses_auto_other";

const CATALOG_JSON: &str = r#"{
  "test": {
    "id": "test",
    "name": "Test",
    "env": [],
    "npm": "@ai-sdk/openai",
    "models": {
      "alpha": {
        "id": "alpha",
        "name": "Alpha",
        "attachment": false,
        "reasoning": false,
        "temperature": true,
        "tool_call": true,
        "limit": { "context": 32000, "output": 4096 },
        "modalities": { "input": ["text"], "output": ["text"] }
      }
    }
  }
}"#;

struct OkModel;

impl ModelClient for OkModel {
    fn stream(&self, _request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        let events = vec![
            LlmEvent::StepStart,
            LlmEvent::TextStart,
            LlmEvent::TextDelta {
                delta: "done".to_owned(),
            },
            LlmEvent::TextEnd {
                text: "done".to_owned(),
            },
            LlmEvent::Finish {
                reason: "stop".to_owned(),
                usage: Usage::default(),
            },
        ];
        Box::pin(async move { Ok(Box::pin(stream::iter(events)) as LlmStream) })
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    directory: std::path::PathBuf,
    other_directory: std::path::PathBuf,
    store: Arc<Store>,
    state: AppState,
    automations: Arc<AutomationService>,
}

#[allow(clippy::too_many_lines)]
async fn harness(automations_enabled: bool) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("project");
    let other_directory = dir.path().join("other");
    let cfg_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::create_dir_all(&other_directory).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_file = cfg_dir.join("escape.json");
    let cfg_content = json!({
        "automations": automations_enabled,
        "model": "test/alpha",
        "providers": { "test": { "api_key": "fake" } },
    })
    .to_string();
    std::fs::write(&cfg_file, &cfg_content).unwrap();

    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(&directory)
                .with_env("HOME", dir.path().to_string_lossy())
                .with_env("USERPROFILE", dir.path().to_string_lossy())
                .with_env("XDG_CONFIG_HOME", cfg_dir.to_string_lossy())
                .with_env(
                    "ProgramData",
                    dir.path().join("programdata").to_string_lossy(),
                )
                .with_env("ESCAPE_CONFIG", cfg_file.to_string_lossy())
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .unwrap(),
    );
    let store = Arc::new(Store::open(dir.path().join("data.sqlite")).await.unwrap());
    let ts = now_millis();
    store
        .create_session(NewSession {
            id: SESSION.to_owned(),
            parent_id: None,
            project_id: "prj_auto_main".to_owned(),
            directory: directory.to_string_lossy().into_owned(),
            title: Some("auto main".to_owned()),
            agent: None,
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: ts,
        })
        .await
        .unwrap();
    store
        .create_session(NewSession {
            id: SESSION_OTHER.to_owned(),
            parent_id: None,
            project_id: escape_types::project_id_from_directory(&other_directory.to_string_lossy())
                .as_str()
                .to_owned(),
            directory: other_directory.to_string_lossy().into_owned(),
            title: Some("auto other".to_owned()),
            agent: None,
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: ts,
        })
        .await
        .unwrap();

    let catalog = Arc::new(Catalog::from_snapshot(CATALOG_JSON).unwrap());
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
        directory.clone(),
    )
    .without_web_dist()
    .with_store(Arc::clone(&store))
    .with_config(Arc::clone(&config))
    .with_catalog(Arc::clone(&catalog));

    let sink = Arc::new(BusSink::from_state(&state));
    let broker = Arc::new(PermissionBroker::from_state(&state));
    let runtime = Runtime::new_with_model_client(
        RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::clone(&config),
            catalog: Arc::new(CatalogCell::from_arc(catalog)),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().unwrap())),
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink: Arc::clone(&sink) as Arc<dyn escape_runtime::EventSink>,
            permissions: broker,
        },
        Arc::new(OkModel) as Arc<dyn ModelClient>,
    );
    let automations = Arc::new(
        AutomationService::new((*store).clone(), Arc::clone(&config), runtime.clone())
            .with_sink(sink),
    );
    runtime.set_automations(Arc::clone(&automations));
    let state = state.with_runtime(Arc::new(runtime));

    // Confirm `set_automations` is shared across clones of `AppState`.
    let cloned = state.clone();
    assert!(cloned.automations().is_none());
    state.set_automations(Arc::clone(&automations));
    assert!(cloned.automations().is_some());

    Harness {
        _dir: dir,
        directory,
        other_directory,
        store,
        state,
        automations,
    }
}

async fn call(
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

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn automation_full_crud_pause_resume_run_runs_and_sse() {
    let h = harness(true).await;
    let app = router(h.state.clone());

    // Subscribe to SSE before mutating so we observe `automation.updated`.
    let sse_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/event?types=automation.updated")
                .header(ACCEPT_ENCODING, "gzip, br")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_response.status(), StatusCode::OK);
    assert!(
        !sse_response.headers().contains_key(CONTENT_ENCODING),
        "SSE must never be compressed"
    );
    let mut sse_body = sse_response.into_body();
    let connected = tokio::time::timeout(Duration::from_secs(2), sse_body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&connected.into_data().unwrap()).contains("server.connected"));

    // Create a session-scoped automation.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "nightly check",
            "trigger": { "type": "every", "every": "5 minutes" },
            "action": { "type": "prompt", "prompt": "check health" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let created = body.unwrap()["data"].clone();
    let id = created["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("aut_"), "{id}");
    assert_eq!(created["status"], "active");
    assert_eq!(created["name"], "nightly check");

    let created_frame = tokio::time::timeout(Duration::from_secs(2), sse_body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let created_text = String::from_utf8_lossy(&created_frame.into_data().unwrap()).into_owned();
    assert!(
        created_text.contains("\"automation.updated\""),
        "{created_text}"
    );
    assert!(created_text.contains(&id), "{created_text}");

    // Create a second directory-only automation (omitting directory defaults to server location).
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "name": "dir only",
            "directory": h.other_directory.to_string_lossy(),
            "trigger": { "type": "every", "every": "10 minutes" },
            "action": { "type": "prompt", "prompt": "ping", "to": { "session": SESSION_OTHER } }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let second_id = body.unwrap()["data"]["id"].as_str().unwrap().to_owned();

    // List all, filter by sessionID, filter by directory.
    let (status, body) = call(&app, Method::GET, "/api/experimental/automation", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"].as_array().unwrap().len(), 2);

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/automation?sessionID={SESSION}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let filtered = body.unwrap()["data"].as_array().unwrap().clone();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], id);

    let encoded_dir =
        url::form_urlencoded::byte_serialize(h.other_directory.to_string_lossy().as_bytes())
            .collect::<String>();
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/automation?directory={encoded_dir}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let by_dir = body.unwrap()["data"].as_array().unwrap().clone();
    assert_eq!(by_dir.len(), 1);
    assert_eq!(by_dir[0]["id"], second_id);

    // Get by id and patch.
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/automation/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"]["id"], id);

    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/experimental/automation/{id}"),
        Some(json!({ "name": "updated check" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"]["name"], "updated check");

    // Pause and resume.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/experimental/automation/{id}/pause"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"]["status"], "paused");

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/experimental/automation/{id}/resume"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"]["status"], "active");

    // Run immediately and verify run history.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/experimental/automation/{id}/run"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"]["runCount"], 1);

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/automation/{id}/runs"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"].as_array().unwrap().len(), 1);

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/automation/{id}/runs?limit=0"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "SchemaError");

    // Delete returns 204 and subsequent GET returns 404.
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("/api/experimental/automation/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none());

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/automation/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "AutomationNotFoundError");

    // Clean up second automation.
    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/experimental/automation/{second_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
