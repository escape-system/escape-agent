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

#[tokio::test]
async fn observer_reset_clears_budget_and_emits_observer_reset_event() {
    use escape_observer::{
        BoxFuture, FlightStrip, ObserverConfig, ObserverEngine, ObserverError, ObserverModel,
        ObserverNotice, ObserverNotifier, ObserverVerdict, RepairExecutor, RepairOutcome,
        SystemClock, TreeRow,
    };

    struct FixedNotifyModel;
    impl ObserverModel for FixedNotifyModel {
        fn judge<'a>(
            &'a self,
            _input: &'a str,
            _cfg: &'a ObserverConfig,
        ) -> BoxFuture<'a, Result<String, ObserverError>> {
            Box::pin(async {
                Ok(r#"{"action":"repair","target":"tc_1","reason":"stuck","repair":{"kind":"notify","args":{"message":"ping"}}}"#.to_owned())
            })
        }

        fn model_ref(&self) -> Option<String> {
            Some("test/observer-judge".to_owned())
        }
    }
    struct OkExecutor;
    impl RepairExecutor for OkExecutor {
        fn apply<'a>(
            &'a self,
            _verdict: &'a ObserverVerdict,
        ) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
            Box::pin(async {
                Ok(RepairOutcome {
                    applied: true,
                    detail: Some("ok".to_owned()),
                })
            })
        }
    }
    struct NullNotifier;
    impl ObserverNotifier for NullNotifier {
        fn notify(&self, _event: ObserverNotice) {}
    }

    let harness = harness().await;
    let engine = Arc::new(ObserverEngine::new(
        ObserverConfig {
            min_interval_ms: 0,
            max_repairs_per_10min: 5,
            max_repairs_per_target_10min: 1,
            ..ObserverConfig::default()
        },
        Arc::new(SystemClock),
        Arc::new(FixedNotifyModel),
        Arc::new(OkExecutor),
        Arc::new(NullNotifier),
    ));
    let now = now_millis();
    engine.observe_start(FlightStrip {
        id: "obs_1".to_owned(),
        root_id: harness.root.clone(),
        session_id: harness.root.clone(),
        agent: "engineer".to_owned(),
        tool_call_id: "tc_1".to_owned(),
        tool: "shell".to_owned(),
        why: "build".to_owned(),
        expect_s: 10,
        intervene_s: 12,
        started_ms: now - 30_000,
        started_mono_ms: Some(escape_observer::clock::process_mono_ms() - 30_000),
        retryable: true,
        ..FlightStrip::default()
    });
    let tree = vec![TreeRow {
        sid: harness.root.clone(),
        parent: None,
        agent: "engineer".to_owned(),
        state: "busy".to_owned(),
        depth: 0,
        idle_reason: None,
    }];
    let _ = engine.check_now(&harness.root, tree, None).await;

    let state = harness
        .state
        .clone()
        .with_observer_engine(Arc::clone(&engine));
    let mut rx = state.bus().subscribe();
    let app = router(state);

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/experimental/observer?sessionID=ses_root",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit = data(body);
    assert_eq!(audit["model"], "test/observer-judge");
    assert_eq!(audit["budget"]["root_used"], 1);
    assert_eq!(audit["budget"]["root_limit"], 5);
    assert_eq!(audit["budget"]["exhausted"], false);
    assert_eq!(audit["budget"]["target_exhausted"], true);
    assert_eq!(audit["budget"]["window_ms"], 600_000);
    assert!(audit["budget"]["next_reset_ms"].is_i64());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/observer/reset",
        Some(json!({ "sessionID": "ses_root" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let reset = data(body);
    assert_eq!(reset["rootID"], "ses_root");
    assert_eq!(reset["budget"]["root_used"], 0);
    assert_eq!(reset["budget"]["exhausted"], false);
    assert_eq!(reset["budget"]["target_exhausted"], false);
    assert!(reset["budget"].get("next_reset_ms").is_none());

    let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("observer.reset event")
        .expect("event");
    assert_eq!(event.kind, "observer.reset");
    assert_eq!(event.data["rootID"], "ses_root");
    assert_eq!(event.data["budget"]["root_used"], 0);
}
