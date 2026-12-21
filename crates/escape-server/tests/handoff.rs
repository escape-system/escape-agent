//! Offline HTTP scenario tests for hybrid box-backed `POST /api/session/{sid}/handoff`.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{
    Catalog, CatalogCell, LlmClient, LlmError, LlmEvent, LlmRequest, LlmStream, SharedLlmClient,
    Usage,
};
use escape_runtime::{ModelClient, Runtime, RuntimeConfig};
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::{BoxQuery, MessageQuery, NewMessage, NewSession, Order, Store, WriteBox};
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths, now_millis};
use futures_util::future::BoxFuture;
use futures_util::stream;
use serde_json::{Value, json};
use tower::ServiceExt;

struct CapturingModel {
    seen: Arc<Mutex<Vec<LlmRequest>>>,
    response: &'static str,
}

impl ModelClient for CapturingModel {
    fn stream(&self, request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        self.seen.lock().expect("seen lock").push(request);
        let delta = self.response.to_owned();
        let events = vec![
            LlmEvent::TextDelta { delta },
            LlmEvent::Finish {
                reason: "stop".to_owned(),
                usage: Usage {
                    input_tokens: Some(120),
                    output_tokens: Some(40),
                    reasoning_tokens: Some(10),
                    cache_read_input_tokens: Some(0),
                    cache_write_input_tokens: Some(0),
                    cost: Some(0.01),
                    ..Usage::default()
                },
            },
        ];
        Box::pin(async move { Ok(Box::pin(stream::iter(events)) as LlmStream) })
    }
}

async fn setup(
    response: &'static str,
) -> (
    tempfile::TempDir,
    Router,
    Arc<Store>,
    Arc<Mutex<Vec<LlmRequest>>>,
    String,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("escape.db");
    let work_dir = dir.path().join("repo");
    let cfg_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&work_dir).expect("work dir");
    std::fs::create_dir_all(&cfg_dir).expect("cfg dir");
    let cfg_file = cfg_dir.join("escape.json");
    std::fs::write(&cfg_file, "{}").expect("cfg json");
    let directory = work_dir.to_string_lossy().into_owned();

    let store = Arc::new(Store::open(&db_path).await.expect("store"));
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(&work_dir)
                .with_env("HOME", dir.path().to_string_lossy())
                .with_env("XDG_CONFIG_HOME", cfg_dir.to_string_lossy())
                .with_env("ESCAPE_CONFIG", cfg_file.to_string_lossy())
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .expect("config"),
    );
    let catalog = Arc::new(
        escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
            .with_base(Catalog::default())
            .with_builtins(true)
            .build()
            .expect("catalog"),
    );
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 1,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        work_dir,
    )
    .without_web_dist()
    .with_store(Arc::clone(&store))
    .with_config(Arc::clone(&config))
    .with_catalog(Arc::clone(&catalog));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::new(BusSink::from_state(&state));
    let broker = Arc::new(PermissionBroker::from_state(&state));
    let runtime = Runtime::new_with_model_client(
        RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::clone(&config),
            catalog: Arc::new(CatalogCell::from_arc(catalog)),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("llm"))),
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink: sink as Arc<dyn escape_runtime::EventSink>,
            permissions: broker,
        },
        Arc::new(CapturingModel {
            seen: Arc::clone(&seen),
            response,
        }) as Arc<dyn ModelClient>,
    );
    let app = router(state.with_runtime(Arc::new(runtime)));
    (dir, app, store, seen, directory)
}

async fn post_json(app: &Router, uri: &str, payload: Value) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .expect("req"),
        )
        .await
        .expect("resp");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1 << 20).await.expect("body");
    (status, serde_json::from_slice(&bytes).expect("json"))
}

const STRUCTURED_MAX_RESPONSE: &str = r#"
<handoff-summary>
Goal: Finish phase 2 cleanly. Keep all offline gates green.
</handoff-summary>
<box key="handoff-state" title="State & Constraints" description="Active goal and phase matrix">
- Phase 1 complete
- Phase 2 pending verification
</box>
<box key="handoff-errors" title="Errors & Fixes" description="Dead ends not to repeat">
- Avoid double cooldown prefix
</box>
"#;

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn handoff_persists_generated_and_carried_boxes_in_new_tree_without_mutating_source() {
    let (_dir, app, store, seen, directory) = setup(STRUCTURED_MAX_RESPONSE).await;
    let now = now_millis();

    store
        .create_session(NewSession {
            id: "ses_empty".to_owned(),
            parent_id: None,
            project_id: "prj_handoff".to_owned(),
            directory: directory.clone(),
            title: Some("Empty".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({ "providerID": "opendesign", "id": "deepseek-v4.1-flash-1214", "variant": "high" })),
            metadata: None,
            permissions: None,
            time_created: now,
        })
        .await
        .expect("empty session");

    let (status, err) = post_json(
        &app,
        "/api/session/ses_empty/handoff",
        json!({ "level": "extreme" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    let (status, err) = post_json(
        &app,
        "/api/session/ses_empty/handoff",
        json!({ "level": "low" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    store
        .create_session(NewSession {
            id: "ses_src".to_owned(),
            parent_id: None,
            project_id: "prj_handoff".to_owned(),
            directory: directory.clone(),
            title: Some("Main chat".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({ "providerID": "opendesign", "id": "deepseek-v4.1-flash-1214", "variant": "high" })),
            metadata: Some(json!({
                "flags": { "complex": { "enabled": true, "level": 2 } },
                "acpSessionID": "acp_old_123",
                "subagent": { "depth": 1 }
            })),
            permissions: None,
            time_created: now,
        })
        .await
        .expect("src session");
    store
        .append_message(NewMessage {
            id: "msg_u1".to_owned(),
            session_id: "ses_src".to_owned(),
            kind: "user".to_owned(),
            data: json!({ "time": { "created": now }, "text": "Plan phase 2 cleanly." }),
            time_created: now,
        })
        .await
        .expect("append user");

    // Seed tree, session, and project boxes on the source session.
    for (scope, key, content) in [
        ("tree", "db-invariants", "Keep WAL untouched."),
        ("session", "phase-notes", "Scratchpad for phase 2."),
        ("project", "repo-wide", "Shared across all chats."),
    ] {
        store
            .write_box_scoped(
                WriteBox {
                    project_id: Some("prj_handoff".to_owned()),
                    root_id: "ses_src".to_owned(),
                    owner_session: "ses_src".to_owned(),
                    scope: Some(scope.to_owned()),
                    key: key.to_owned(),
                    title: Some(key.to_owned()),
                    description: Some(format!("{scope} box desc")),
                    kind: Some("stable".to_owned()),
                    tags: Some(vec![]),
                    content: content.to_owned(),
                    expected_revision: None,
                },
                false,
            )
            .await
            .expect("seed box");
    }

    let (status, body) = post_json(
        &app,
        "/api/session/ses_src/handoff",
        json!({
            "level": "max",
            "note": "Keep phase 2 constraints"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Summarizer received exact model, variant, empty tools, no tool_choice, and focus note.
    {
        let captured = seen.lock().expect("seen lock");
        assert_eq!(captured.len(), 1);
        let req = &captured[0];
        assert_eq!(req.model.provider.id, "opendesign");
        assert_eq!(req.model.model.id, "deepseek-v4.1-flash-1214");
        assert_eq!(
            req.model.variant.as_ref().map(|v| v.id.as_str()),
            Some("high")
        );
        assert!(req.tools.is_empty());
        assert_eq!(req.options.tool_choice, None);
        let prompt_text = format!("{:?}", req.messages);
        assert!(prompt_text.contains("MAX (hybrid"), "{prompt_text}");
        assert!(
            prompt_text.contains("Keep phase 2 constraints"),
            "{prompt_text}"
        );
    }

    // Source session stayed completely untouched.
    let src_msgs = store
        .list_messages(MessageQuery {
            session_id: "ses_src".to_owned(),
            limit: 20,
            order: Order::Asc,
            cursor: None,
            kind: None,
        })
        .await
        .expect("src msgs");
    assert_eq!(src_msgs.items.len(), 1);

    // New session preserves model, variant, agent, flags, and strips ephemeral keys.
    let new_session = &body["data"]["session"];
    let new_id = new_session["id"].as_str().expect("new session id");
    assert_ne!(new_id, "ses_src");
    assert!(new_session.get("parentID").is_none());
    assert_eq!(new_session["agent"], "engineer");
    assert_eq!(new_session["model"]["providerID"], "opendesign");
    assert_eq!(new_session["model"]["id"], "deepseek-v4.1-flash-1214");
    assert_eq!(new_session["model"]["variant"], "high");
    assert_eq!(new_session["metadata"]["flags"]["complex"]["level"], 2);
    assert!(new_session["metadata"].get("acpSessionID").is_none());
    assert!(new_session["metadata"].get("subagent").is_none());
    assert_eq!(
        new_session["metadata"]["handoff"]["fromSessionID"],
        "ses_src"
    );
    assert_eq!(new_session["metadata"]["handoff"]["level"], "max");

    // New session tree scope holds generated + carried boxes (NOT duplicated project box).
    let tree_boxes = store
        .list_boxes(BoxQuery {
            root_id: new_id.to_owned(),
            scope: Some("tree".to_owned()),
            limit: 50,
            ..BoxQuery::default()
        })
        .await
        .expect("new tree boxes");
    let keys: Vec<&str> = tree_boxes
        .items
        .iter()
        .filter_map(|row| row["key"].as_str())
        .collect();
    assert_eq!(
        keys,
        vec![
            "db-invariants",
            "handoff-errors",
            "handoff-state",
            "phase-notes"
        ]
    );
    assert_eq!(
        body["data"]["handoff"]["boxes"].as_array().map(Vec::len),
        Some(4)
    );

    // Seeded compaction summary contains compact handover + box_read manifest.
    let new_msgs = store
        .list_messages(MessageQuery {
            session_id: new_id.to_owned(),
            limit: 20,
            order: Order::Asc,
            cursor: None,
            kind: None,
        })
        .await
        .expect("new msgs");
    assert_eq!(new_msgs.items.len(), 1);
    let seeded = &new_msgs.items[0];
    assert_eq!(seeded["type"], "compaction");
    assert_eq!(seeded["status"], "completed");
    assert_eq!(seeded["level"], "light");
    let llm_history = escape_runtime::prompt::messages_from_store(&new_msgs.items);
    assert_eq!(llm_history.len(), 1);
    let rendered = format!("{:?}", llm_history[0]);
    assert!(rendered.contains("Finish phase 2 cleanly."), "{rendered}");
    assert!(rendered.contains("box_read"), "{rendered}");
    assert!(rendered.contains("handoff-state"), "{rendered}");
    assert!(rendered.contains("db-invariants"), "{rendered}");
    assert!(rendered.contains("phase-notes"), "{rendered}");

    // Opting out of copyExistingBoxes with `low` writes zero tree boxes.
    let (status, low_body) = post_json(
        &app,
        "/api/session/ses_src/handoff",
        json!({ "level": "low", "copyExistingBoxes": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{low_body}");
    assert_eq!(low_body["data"]["handoff"]["boxes"], json!([]));
}
