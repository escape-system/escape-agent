use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_server::{AppState, router};
use escape_store::{NewSession, Store};
use escape_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::json;

use crate::support::{NoopModel, call, data, harness};

#[tokio::test]
async fn subagent_tree_and_peer_message() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/subagent/tree?sessionID=ses_child",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree failed: {body:?}");
    let tree = data(body);
    assert_eq!(tree["root"], "ses_root");
    let nodes = tree["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["id"], "ses_root");
    assert!(nodes[0].get("parentID").is_none());
    assert_eq!(nodes[0]["childCount"], 1);
    assert_eq!(nodes[1]["id"], "ses_child");
    assert_eq!(nodes[1]["parentID"], "ses_root");
    assert_eq!(nodes[1]["depth"], 1);
    assert_eq!(nodes[1]["agent"], "engineer");
    assert_eq!(nodes[1]["model"], "test/alpha");

    let (status, _) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/subagent/tree?sessionID=ses_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/subagent/ses_child/message",
        Some(json!({"text": "check the tests", "delivery": "queue"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "message failed: {body:?}");
    let item = data(body);
    assert!(item["id"].as_str().unwrap().starts_with("msg_"));
    assert_eq!(item["sessionID"], "ses_child");
    assert_eq!(item["type"], "synthetic");
    assert_eq!(item["payload"]["text"], "check the tests");
    assert_eq!(item["payload"]["peer"], true);
    assert_eq!(item["delivery"], "queue");

    let inbox = harness.store.list_inbox(&harness.child).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["id"], item["id"]);

    // The route writes a wire-valid inbox item: `Session.Inbox.Item` only has
    // user/synthetic/compaction/move, so a client decoder cannot drop it.
    for queued in &inbox {
        let kind = queued["type"].as_str().unwrap();
        assert!(
            matches!(kind, "user" | "synthetic" | "compaction" | "move"),
            "off-wire inbox kind {kind:?}: {queued}"
        );
    }

    let (status, _) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/subagent/ses_missing/message",
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Steering delivery atomically writes both the inbox row and the synthetic peer transcript row.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/subagent/ses_child/message",
        Some(json!({"text": "focus on clippy first", "delivery": "steer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "steer message failed: {body:?}");
    let steered = data(body);
    let steer_id = steered["id"].as_str().unwrap();
    assert_eq!(steered["delivery"], "steer");
    assert_eq!(steered["type"], "synthetic");

    let inbox = harness.store.list_inbox(&harness.child).await.unwrap();
    assert!(
        inbox
            .iter()
            .any(|row| row["id"] == steer_id && row["delivery"] == "steer")
    );

    let transcript_row = harness
        .store
        .get_message(&harness.child, steer_id)
        .await
        .unwrap()
        .expect("steer message must materialize into child transcript immediately");
    assert_eq!(transcript_row["type"], "synthetic");
    assert_eq!(transcript_row["text"], "focus on clippy first");
    assert_eq!(transcript_row["peer"], true);
    assert_eq!(transcript_row["metadata"]["source"], "peer");
    assert_eq!(transcript_row["metadata"]["from"], "user");
    assert_eq!(transcript_row["metadata"]["agent"], "user");
    assert_eq!(transcript_row["metadata"]["kind"], "note");
    assert_eq!(transcript_row["metadata"]["messageID"], steer_id);
}

#[tokio::test]
async fn subagent_tree_includes_peer_coordinator() {
    let harness = harness().await;
    harness
        .store
        .create_session_with_tree(
            escape_store::NewSession {
                id: "ses_org".to_owned(),
                parent_id: None,
                project_id: "prj_test".to_owned(),
                directory: "/tmp/one".to_owned(),
                title: Some("Organizer".to_owned()),
                agent: Some("organizer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: Some(json!({"peerID": harness.root})),
                permissions: None,
                time_created: now_millis(),
            },
            escape_store::NewSessionTree {
                root_id: harness.root.clone(),
                depth: 0,
                role: "coordinator".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("peer organizer");

    harness
        .store
        .create_session_with_tree(
            escape_store::NewSession {
                id: "ses_worker".to_owned(),
                parent_id: Some(harness.root.clone()),
                project_id: "prj_test".to_owned(),
                directory: "/tmp/one".to_owned(),
                title: Some("Worker".to_owned()),
                agent: Some("general".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: Some(json!({"coordinatorID": "ses_org"})),
                permissions: None,
                time_created: now_millis() + 10,
            },
            escape_store::NewSessionTree {
                root_id: harness.root.clone(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: false,
            },
        )
        .await
        .expect("worker");

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/subagent/tree?sessionID=ses_org",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree failed: {body:?}");
    let tree = data(body);
    assert_eq!(tree["root"], harness.root);
    let nodes = tree["nodes"].as_array().unwrap();
    let org_idx = nodes
        .iter()
        .position(|n| n["id"] == "ses_org")
        .expect("organizer node in tree");
    let worker_idx = nodes
        .iter()
        .position(|n| n["id"] == "ses_worker")
        .expect("worker node in tree");
    assert!(
        org_idx < worker_idx,
        "peer organizer should precede child workers beneath root: {nodes:?}"
    );
    let org = &nodes[org_idx];
    assert!(org.get("parentID").is_none());
    assert_eq!(org["peerID"], harness.root);
    assert_eq!(org["depth"], 0);
    assert_eq!(org["role"], "coordinator");
}

async fn runtime_app(root: &str) -> (tempfile::TempDir, axum::Router) {
    use escape_config::{ConfigService, LoadOptions};
    use escape_llm::{Catalog, LlmClient, SharedLlmClient};
    use escape_runtime::{Runtime, RuntimeConfig};
    use escape_server::{BusSink, PermissionBroker};
    use escape_tools::ToolRegistry;

    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    store
        .create_session(NewSession {
            id: root.to_owned(),
            parent_id: None,
            project_id: "prj_reopen".to_owned(),
            directory: db.path().to_string_lossy().into_owned(),
            title: Some("HTTP Reopen".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    let home = db.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(db.path())
                .with_env("HOME", home.to_string_lossy().into_owned())
                .with_env("USERPROFILE", home.to_string_lossy().into_owned())
                .with_env(
                    "XDG_CONFIG_HOME",
                    db.path().join("config").to_string_lossy().into_owned(),
                )
                .with_env(
                    "ProgramData",
                    db.path().join("programdata").to_string_lossy().into_owned(),
                )
                .with_env(
                    "ESCAPE_CONFIG",
                    db.path()
                        .join("missing.json")
                        .to_string_lossy()
                        .into_owned(),
                )
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .expect("config loads"),
    );
    let catalog = Arc::new(Catalog::from_snapshot("{}").expect("catalog"));
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: None,
            urls: vec![],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        db.path().to_path_buf(),
    )
    .with_store(Arc::clone(&store))
    .with_config(Arc::clone(&config))
    .with_catalog(Arc::clone(&catalog));

    let broker = Arc::new(PermissionBroker::from_state(&state));
    let sink = Arc::new(BusSink::from_state(&state));
    let runtime = Arc::new(Runtime::new_with_model_client(
        RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::clone(&config),
            catalog: Arc::new(escape_llm::CatalogCell::from_arc(Arc::clone(&catalog))),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink,
            permissions: broker.clone(),
        },
        Arc::new(NoopModel),
    ));
    let app = router(
        state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker),
    );
    (db, app)
}

#[tokio::test]
async fn subagent_tree_reports_runtime_fields_and_followup_prompt_reopens_done_goal() {
    let root = "ses_http_reopen";
    let (_db, app) = runtime_app(root).await;

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/subagent/tree?sessionID={root}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree failed: {body:?}");
    let tree = data(body);
    assert!(tree.get("treeBusy").is_none());
    assert!(tree.get("waitingUser").is_none());
    assert!(tree.get("retries").is_none());
    assert!(tree.get("jobs").is_none());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": root,
            "objective": "Finish full verification",
            "criteria": ["gates pass"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create goal failed: {body:?}");
    let first_goal = data(body)["id"].as_str().unwrap().to_owned();

    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first_goal}"),
        Some(json!({ "status": "blocked" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "block goal failed: {body:?}");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/subagent/tree?sessionID={root}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree waitingUser failed: {body:?}");
    assert_eq!(data(body)["waitingUser"], json!(true));

    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first_goal}"),
        Some(json!({ "status": "done" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "complete goal failed: {body:?}");

    // Explicit reactivation via PATCH remains rejected with 409 Conflict.
    let (status, _) = call(
        &app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first_goal}"),
        Some(json!({ "status": "active" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Continuation user prompt automatically opens a new active goal epoch.
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{root}/prompt"),
        Some(json!({ "text": "Devam et lütfen" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/goal?sessionID={root}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get reopened goal failed: {body:?}");
    let reopened = data(body);
    assert_eq!(reopened["status"], "active");
    assert_ne!(reopened["id"], first_goal);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn session_flags_api_and_slash_commands_cover_root_tools_and_foreman() {
    let sid = "ses_http_flags";
    let (_db, app) = runtime_app(sid).await;

    // Default Basic: full tools (auto), foreman off (auto), no nulls or unset optionals.
    let (status, initial) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{initial:?}");
    let init_data = data(initial);
    assert_eq!(init_data["effective"]["rootTools"], "full");
    assert_eq!(init_data["effective"]["rootToolsSource"], "auto");
    assert_eq!(init_data["effective"]["foremanEnabled"], false);
    assert_eq!(init_data["effective"]["foremanSource"], "auto");
    assert!(init_data["flags"].get("rootTools").is_none());
    assert!(init_data["flags"].get("foreman").is_none());
    assert!(!init_data.to_string().contains("null"));

    // Upgrading to L4 switches defaults to orchestrator + foreman enabled.
    let (status, l4) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "complex": { "enabled": true, "level": 4 }, "heavy": { "primary": true } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{l4:?}");
    let l4_data = data(l4);
    assert_eq!(l4_data["effective"]["rootTools"], "orchestrator");
    assert_eq!(l4_data["effective"]["rootToolsSource"], "auto");
    assert_eq!(l4_data["effective"]["foremanEnabled"], true);
    assert_eq!(l4_data["effective"]["foremanSource"], "auto");
    assert_eq!(l4_data["effective"]["heavyPrimaryEffective"], false);
    assert_eq!(l4_data["effective"]["organizerAllowed"], true);

    // Slash commands `/roottools` and `/foreman` persist sticky manual overrides across level changes.
    for (cmd, field, expected, src_field) in [
        (
            "/roottools readonly",
            "rootTools",
            json!("readonly"),
            "rootToolsSource",
        ),
        (
            "/foreman off",
            "foremanEnabled",
            json!(false),
            "foremanSource",
        ),
    ] {
        let (status, _) = call(
            &app,
            Method::POST,
            &format!("/api/session/{sid}/prompt"),
            Some(json!({ "text": cmd })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cmd}");
        let (status, got) = call(
            &app,
            Method::GET,
            &format!("/api/session/{sid}/flags"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let d = data(got);
        assert_eq!(d["effective"][field], expected, "{cmd}: {d:?}");
        assert_eq!(d["effective"][src_field], "manual", "{cmd}: {d:?}");
    }

    // Switching back to L1 preserves manual overrides until explicitly reset with `auto` / `null`.
    let (status, l1) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "complex": { "enabled": true, "level": 1 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let l1_data = data(l1);
    assert_eq!(l1_data["effective"]["rootTools"], "readonly");
    assert_eq!(l1_data["effective"]["foremanEnabled"], false);

    let (status, reset) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "rootTools": null, "foreman": { "enabled": null } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reset:?}");
    let reset_data = data(reset);
    assert_eq!(reset_data["effective"]["rootTools"], "full");
    assert_eq!(reset_data["effective"]["rootToolsSource"], "auto");
    assert_eq!(reset_data["effective"]["foremanEnabled"], true);
    assert_eq!(reset_data["effective"]["foremanSource"], "auto");
    assert!(reset_data["flags"].get("rootTools").is_none());
    assert!(reset_data["flags"].get("foreman").is_none());

    // `/complex 4` must unlock Complex Level 4 (`max_depth = 5`, `organizerAllowed = true`, `orchestrator`),
    // while `/complex 6` sets Level 4 with custom `max_depth = 6`.
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "/complex 4" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, c4) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    let c4_data = data(c4);
    assert_eq!(c4_data["flags"]["complex"]["level"], 4);
    assert_eq!(c4_data["effective"]["maxDepth"], 5);
    assert_eq!(c4_data["effective"]["organizerAllowed"], true);
    assert_eq!(c4_data["effective"]["rootTools"], "orchestrator");

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "/complex 6" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, c6) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    let c6_data = data(c6);
    assert_eq!(c6_data["flags"]["complex"]["level"], 4);
    assert_eq!(c6_data["effective"]["maxDepth"], 6);
}
