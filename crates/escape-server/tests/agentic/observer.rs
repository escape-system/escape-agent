use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_server::{AppState, router};
use escape_store::{NewRepair, NewSession, Store};
use escape_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::json;

use crate::support::{NoopModel, call, data, harness};

#[tokio::test]
async fn observer_audit_keeps_durable_repairs_without_engine() {
    let harness = harness().await;
    harness
        .store
        .record_repair(NewRepair {
            id: "obr_test".to_owned(),
            root_id: harness.root.clone(),
            target_id: "tool_1".to_owned(),
            kind: "retry_tool".to_owned(),
            reason: "the tool failed".to_owned(),
            args_hash: "hash".to_owned(),
            attempt: 1,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/observer?sessionID=ses_root",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit = data(body);
    assert_eq!(audit["enabled"], false);
    assert_eq!(audit["repairs"].as_array().unwrap().len(), 1);
    assert!(audit.get("budget").is_none());

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/observer/repairs?sessionID=ses_root&limit=5",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let repairs = data(body);
    assert_eq!(repairs.as_array().unwrap().len(), 1);
    assert_eq!(repairs[0]["id"], "obr_test");

    let (status, _) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/observer?sessionID=ses_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn observer_check_requires_runtime_and_known_session() {
    let harness = harness().await;

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/observer/check",
        Some(json!({ "sessionID": harness.root })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/observer/check",
        Some(json!({ "sessionID": "ses_missing" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "SessionNotFoundError");
}

#[tokio::test]
async fn observer_check_without_observer_is_503() {
    use escape_config::{ConfigService, LoadOptions};
    use escape_llm::{Catalog, LlmClient, SharedLlmClient};
    use escape_runtime::{Runtime, RuntimeConfig};
    use escape_server::{BusSink, PermissionBroker};
    use escape_tools::ToolRegistry;

    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let session = "ses_observer";
    store
        .create_session(NewSession {
            id: session.to_owned(),
            parent_id: None,
            project_id: "prj_observer".to_owned(),
            directory: db.path().to_string_lossy().into_owned(),
            title: Some("observer check".to_owned()),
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

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/observer/check",
        Some(json!({ "sessionID": session })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");
}
