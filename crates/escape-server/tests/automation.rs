//! Experimental automation HTTP route tests, slash command expansion, SSE
//! publication, error mapping, and `AppState::set_automations`/`automations`.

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

#[tokio::test]
async fn automation_honest_rejections_and_not_found_errors() {
    let h = harness(true).await;
    let app = router(h.state);

    // Code mode action is rejected honestly (400 InvalidRequestError).
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "code job",
            "trigger": { "type": "every", "every": "1 minute" },
            "action": { "type": "code", "code": "return 1;" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    // Event trigger is rejected honestly (400 InvalidRequestError).
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "event job",
            "trigger": { "type": "event", "server": "srv", "event": "ping" },
            "action": { "type": "prompt", "prompt": "hi" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    // Cross-project target session -> 403 ForbiddenError.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "cross project",
            "trigger": { "type": "every", "every": "5 minutes" },
            "action": { "type": "prompt", "prompt": "hi", "to": { "session": SESSION_OTHER } }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ForbiddenError");

    // Unknown session -> 404 SessionNotFoundError.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": "ses_missing",
            "name": "bad session",
            "trigger": { "type": "every", "every": "5 minutes" },
            "action": { "type": "prompt", "prompt": "hi" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "SessionNotFoundError");

    // Missing automation -> 404 AutomationNotFoundError across every item route.
    for (method, suffix) in [
        (Method::GET, ""),
        (Method::PATCH, ""),
        (Method::DELETE, ""),
        (Method::POST, "/pause"),
        (Method::POST, "/resume"),
        (Method::POST, "/run"),
        (Method::GET, "/runs"),
    ] {
        let body = (method == Method::PATCH).then(|| json!({"name": "x"}));
        let (status, resp) = call(
            &app,
            method,
            &format!("/api/experimental/automation/aut_missing{suffix}"),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{resp:?}");
        assert_eq!(resp.unwrap()["_tag"], "AutomationNotFoundError");
    }
}

#[tokio::test]
async fn automation_disabled_returns_403_hides_list_and_omits_command() {
    let h = harness(false).await;
    let app = router(h.state);

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "blocked",
            "trigger": { "type": "every", "every": "5 minutes" },
            "action": { "type": "prompt", "prompt": "hi" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ForbiddenError");

    // Seed a row directly to confirm GET hides disabled dirs while DELETE still reaches it.
    let seeded = h
        .store
        .create_automation(escape_store::NewAutomation {
            id: None,
            project_id: escape_types::ProjectId::from_wire("prj_auto_main"),
            session_id: Some(escape_types::SessionId::from_wire(SESSION)),
            directory: h.directory.to_string_lossy().into_owned(),
            name: "existing".to_owned(),
            trigger: escape_types::AutomationTrigger::Every {
                every: "5 minutes".to_owned(),
                tz: Some("UTC".to_owned()),
            },
            tz: "UTC".to_owned(),
            action: escape_types::AutomationAction::Prompt {
                prompt: "hi".to_owned(),
                to: escape_types::AutomationTarget::Session(escape_types::SessionTarget {
                    session: escape_types::SessionId::from_wire(SESSION),
                }),
            },
            status: escape_types::AutomationStatus::Active,
            next_due_at: Some(now_millis() + 60_000),
            expires_at: None,
            state: None,
            event_position: None,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    let (status, body) = call(&app, Method::GET, "/api/experimental/automation", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.unwrap()["data"].as_array().unwrap().is_empty());

    let (status, body) = call(&app, Method::GET, "/api/command", None).await;
    assert_eq!(status, StatusCode::OK);
    let commands = body.unwrap()["data"].as_array().unwrap().clone();
    assert!(
        !commands.iter().any(|cmd| cmd["name"] == "automation"),
        "disabled automations must hide /automation command"
    );

    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/experimental/automation/{}", seeded.id.as_str()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    drop(h.automations);
}

#[tokio::test]
async fn automation_routes_require_service_503() {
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
        std::env::temp_dir(),
    )
    .without_web_dist();
    let app = router(state);

    for (method, uri, body) in [
        (Method::GET, "/api/experimental/automation", None),
        (
            Method::POST,
            "/api/experimental/automation",
            Some(json!({
                "name": "x",
                "trigger": { "type": "every", "every": "5 minutes" },
                "action": { "type": "prompt", "prompt": "hi" }
            })),
        ),
        (Method::GET, "/api/experimental/automation/aut_x", None),
        (
            Method::PATCH,
            "/api/experimental/automation/aut_x",
            Some(json!({"name": "y"})),
        ),
        (Method::DELETE, "/api/experimental/automation/aut_x", None),
        (
            Method::POST,
            "/api/experimental/automation/aut_x/pause",
            None,
        ),
        (
            Method::POST,
            "/api/experimental/automation/aut_x/resume",
            None,
        ),
        (Method::POST, "/api/experimental/automation/aut_x/run", None),
        (Method::GET, "/api/experimental/automation/aut_x/runs", None),
    ] {
        let (status, resp) = call(&app, method, uri, body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert_eq!(resp.unwrap()["_tag"], "ServiceUnavailableError", "{uri}");
    }
}

#[tokio::test]
async fn automation_slash_command_is_listed_and_expanded() {
    let h = harness(true).await;
    let app = router(h.state);

    let (status, body) = call(&app, Method::GET, "/api/command", None).await;
    assert_eq!(status, StatusCode::OK);
    let commands = body.unwrap()["data"].as_array().unwrap().clone();
    let found = commands
        .iter()
        .find(|cmd| cmd["name"] == "automation")
        .expect("/automation command should be exposed when enabled");
    assert!(found["description"].is_string());

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{SESSION}/command"),
        Some(json!({ "name": "automation", "text": "remind me every hour" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let page = h
        .store
        .list_messages(MessageQuery {
            session_id: SESSION.to_owned(),
            limit: 10,
            order: Order::Asc,
            cursor: None,
            kind: Some("user".to_owned()),
        })
        .await
        .unwrap();
    let text = page.items[0]["text"].as_str().unwrap();
    assert!(
        text.contains(AUTOMATION_COMMAND_PROMPT),
        "user message must expand AUTOMATION_COMMAND_PROMPT: {text}"
    );
    assert!(text.contains("remind me every hour"), "{text}");
}
