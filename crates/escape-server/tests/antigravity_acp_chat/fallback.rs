use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, CatalogCell, LlmClient, SharedLlmClient};
use escape_runtime::{Runtime, RuntimeConfig};
use escape_server::data::antigravity_acp::AntigravityAcpTurnHook;
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::Store;
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::scripts::fallback_script;
use crate::support::{RejectHttpModel, call};

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn acp_falls_back_to_system_instructions_and_guards_sync_subagent_deadlock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");

    let acp_log = tmp.path().join("acp-fallback-log.jsonl");
    let fake_bin = tmp.path().join("fake-fallback-agy");
    let script = fallback_script(&acp_log);
    std::fs::write(&fake_bin, script).expect("write fake fallback agy");
    let mut perms = std::fs::metadata(&fake_bin).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_bin, perms).expect("chmod");

    let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
    cfg.configured_binary = Some(fake_bin);
    cfg.user_home = Some(tmp.path().to_path_buf());
    let acp = Arc::new(AntigravityAcpManager::new(cfg));
    std::fs::create_dir_all(&acp.profile().acp_dir).expect("acp dir");
    std::fs::write(&acp.profile().token_path, "{}").expect("token");

    let store = Arc::new(
        Store::open(&tmp.path().join("db.sqlite"))
            .await
            .expect("db"),
    );
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(&repo)
                .with_env(
                    "ESCAPE_CONFIG",
                    repo.join("missing.json").display().to_string(),
                )
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .expect("config"),
    );
    let mut catalog = Catalog::from_snapshot("{}").expect("empty catalog");
    acp.overlay_catalog(&mut catalog);
    let catalog = Arc::new(catalog);
    let catalog_cell = Arc::new(CatalogCell::from_arc(Arc::clone(&catalog)));

    let info = ServerInfo {
        version: "test".to_owned(),
        pid: 1,
        hostname: None,
        urls: vec![],
        paths: ServerPaths {
            tmp: tmp.path().display().to_string(),
        },
        capabilities: None,
    };
    let base_state = AppState::new(info, None, repo.clone())
        .with_store(Arc::clone(&store))
        .with_config(Arc::clone(&config))
        .with_catalog(Arc::clone(&catalog))
        .with_antigravity_acp(Arc::clone(&acp));

    let broker = Arc::new(PermissionBroker::from_state(&base_state));
    let sink = Arc::new(BusSink::from_state(&base_state));
    let runtime = Arc::new(
        Runtime::new_with_model_client(
            RuntimeConfig {
                store: Arc::clone(&store),
                config: Arc::clone(&config),
                catalog: catalog_cell,
                client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
                tools: Arc::new(ToolRegistry::with_defaults()),
                sink,
                permissions: broker.clone(),
            },
            Arc::new(RejectHttpModel),
        )
        .with_harness_turn(Arc::new(AntigravityAcpTurnHook::new(Arc::clone(&acp)))),
    );
    runtime.start().await.expect("runtime start");
    let app = router(
        base_state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker),
    );

    let (st, ses) = call(&app, Method::POST, "/api/session", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    let sid = ses["data"]["id"].as_str().expect("sid").to_owned();

    let (st, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/model"),
        Some(json!({
            "model": { "providerID": "antigravity-acp", "id": "gemini-4-hydrogen", "variant": "xhigh" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "complex": { "enabled": true, "level": 4 } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Calling subagent with background: true on bridge works cleanly (note: organizer resolves to ACP parent model and spawns asynchronously).
    let (st, spawn_bg) = call(
        &app,
        Method::POST,
        "/api/experimental/mcp/tools/call",
        Some(json!({
            "sessionID": sid,
            "directTools": false,
            "name": "subagent",
            "arguments": {
                "agent": "organizer",
                "description": "Async org",
                "prompt": "Coordinate check",
                "background": true
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{spawn_bg:?}");
    assert_eq!(spawn_bg["data"]["isError"], false, "{spawn_bg:?}");

    // Now send normal user prompt -> since agent omits append capability, fallback <system-instructions> is prepended!
    let (st, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Diagnose bug" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        &app,
        Method::POST,
        &format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let log_text = std::fs::read_to_string(&acp_log).expect("read fallback log");
    assert!(
        log_text.contains("<system-instructions>") && log_text.contains("Complex Level 4"),
        "expected <system-instructions> fallback when append capability is omitted: {log_text}"
    );
    assert!(
        log_text.contains("\"--agent\"") && log_text.contains("\"escape-agent-harness\""),
        "expected custom agent flag even when append capability is omitted: {log_text}"
    );

    acp.shutdown().await;
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn cli_fallback_without_bridge_keeps_local_direct_tools_enabled() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");

    let acp_log = tmp.path().join("acp-no-bridge-log.jsonl");
    let fake_bin = tmp.path().join("fake-no-bridge-agy");
    let script = fallback_script(&acp_log);
    std::fs::write(&fake_bin, script).expect("write fake agy");
    let mut perms = std::fs::metadata(&fake_bin).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_bin, perms).expect("chmod");

    let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
    cfg.configured_binary = Some(fake_bin);
    cfg.mcp_bridge_exe = Some(repo.join("escape-agent-dummy"));
    cfg.user_home = Some(tmp.path().to_path_buf());
    let acp = Arc::new(AntigravityAcpManager::new(cfg));
    // Deliberately no `set_mcp_bridge`: CLI `run` fallback without an HTTP bridge.
    std::fs::create_dir_all(&acp.profile().acp_dir).expect("acp dir");
    std::fs::write(&acp.profile().token_path, "{}").expect("token");

    let store = Arc::new(
        Store::open(&tmp.path().join("db.sqlite"))
            .await
            .expect("db"),
    );
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(&repo)
                .with_env(
                    "ESCAPE_CONFIG",
                    repo.join("missing.json").display().to_string(),
                )
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .expect("config"),
    );
    let mut catalog = Catalog::from_snapshot("{}").expect("empty catalog");
    acp.overlay_catalog(&mut catalog);
    let catalog = Arc::new(catalog);
    let catalog_cell = Arc::new(CatalogCell::from_arc(Arc::clone(&catalog)));

    let info = ServerInfo {
        version: "test".to_owned(),
        pid: 1,
        hostname: None,
        urls: vec![],
        paths: ServerPaths {
            tmp: tmp.path().display().to_string(),
        },
        capabilities: None,
    };
    let base_state = AppState::new(info, None, repo.clone())
        .with_store(Arc::clone(&store))
        .with_config(Arc::clone(&config))
        .with_catalog(Arc::clone(&catalog))
        .with_antigravity_acp(Arc::clone(&acp));
    let broker = Arc::new(PermissionBroker::from_state(&base_state));
    let sink = Arc::new(BusSink::from_state(&base_state));
    let runtime = Arc::new(
        Runtime::new_with_model_client(
            RuntimeConfig {
                store: Arc::clone(&store),
                config: Arc::clone(&config),
                catalog: catalog_cell,
                client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
                tools: Arc::new(ToolRegistry::with_defaults()),
                sink,
                permissions: broker.clone(),
            },
            Arc::new(RejectHttpModel),
        )
        .with_harness_turn(Arc::new(AntigravityAcpTurnHook::new(Arc::clone(&acp)))),
    );
    runtime.start().await.expect("runtime start");
    let app = router(
        base_state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker),
    );

    let (st, ses) = call(&app, Method::POST, "/api/session", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    let sid = ses["data"]["id"].as_str().expect("sid").to_owned();
    let (st, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/model"),
        Some(json!({
            "model": { "providerID": "antigravity-acp", "id": "gemini-4-hydrogen", "variant": "xhigh" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Basic fallback turn" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        &app,
        Method::POST,
        &format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let log_text = std::fs::read_to_string(&acp_log).expect("read acp log");
    let events: Vec<serde_json::Value> = log_text
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect();
    let new_session = events
        .iter()
        .find(|event| event["event"] == "session/new")
        .expect("session/new logged");
    let server = &new_session["params"]["mcpServers"][0];
    assert_eq!(server["name"], "escape-agent");
    let args: Vec<&str> = server["args"]
        .as_array()
        .expect("mcp args")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        !args.contains(&"--no-direct-tools"),
        "CLI fallback without an HTTP bridge must keep local direct tools: {args:?}"
    );
    assert!(
        !args.contains(&"--read-only"),
        "Basic CLI fallback must not force read-only: {args:?}"
    );
    assert!(args.contains(&"-C"), "{args:?}");

    acp.shutdown().await;
}
