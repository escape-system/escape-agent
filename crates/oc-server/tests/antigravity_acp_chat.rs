//! Offline end-to-end tests for ToS-safe Antigravity ACP chat catalog visibility,
//! model selection, and normal Chat session turn execution (`HarnessTurnHook`).

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use oc_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
use oc_config::{ConfigService, LoadOptions};
use oc_llm::{Catalog, CatalogCell, LlmClient, LlmError, LlmRequest, LlmStream, SharedLlmClient};
use oc_runtime::{ModelClient, Runtime, RuntimeConfig};
use oc_server::data::antigravity_acp::AntigravityAcpTurnHook;
use oc_server::{AppState, BusSink, PermissionBroker, router};
use oc_store::Store;
use oc_tools::ToolRegistry;
use oc_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

const FAKE_CHAT_ACP_PYTHON: &str = r#"#!/usr/bin/env python3
import json, sys, os

args = sys.argv[1:]
if "--version" in args:
    print("1.5.27")
    sys.exit(0)
if args and args[0] == "usage":
    print(json.dumps({"status": "SUCCESS", "command": {"name": "usage", "data": {"groups": []}}}))
    sys.exit(0)

selected_model = "gemini-2.5-pro"

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def default_options():
    return [
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": selected_model,
            "options": [
                {"value": "gemini-4-hydrogen-high", "name": "Gemini 4 Hydrogen (High)"},
                {"value": "gemini-4-hydrogen-xhigh", "name": "Gemini 4 Hydrogen (XHigh)"},
                {"value": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}
            ]
        },
        {
            "id": "thought_level",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": "medium",
            "options": [{"value": "low"}, {"value": "high"}, {"value": "xhigh"}]
        }
    ]

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method", "")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize" and mid is not None:
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.27"},
                "authMethods": [{"id": "oauth-personal", "name": "Google account"}]
            }
        })
    elif method == "session/new" and mid is not None:
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "sess_chat_1", "configOptions": default_options()}
        })
    elif method == "session/set_config_option" and mid is not None:
        if params.get("configId") == "model" and isinstance(params.get("value"), str):
            selected_model = params["value"]
        send({"jsonrpc": "2.0", "id": mid, "result": {"configOptions": default_options()}})
    elif method in ("session/set_mode", "session/close") and mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt" and mid is not None:
        sid = params.get("sessionId")
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": "Thinking deeply... "}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc_read_1",
                    "name": "read",
                    "title": "Read Cargo.toml",
                    "status": "in_progress",
                    "rawInput": {"filePath": "Cargo.toml"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc_read_1",
                    "status": "completed",
                    "rawOutput": {"text": "workspace ok"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"Hydrogen reply ({selected_model})"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "usage_update", "used": 420, "size": 1048576}
            }
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "not found"}})
"#;

struct RejectHttpModel;

impl ModelClient for RejectHttpModel {
    fn stream(
        &self,
        _request: LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<LlmStream, LlmError>> {
        Box::pin(async {
            panic!("antigravity-acp turn must delegate via HarnessTurnHook, never HTTP ModelClient")
        })
    }
}

fn write_fake_chat_agy(dir: &Path) -> std::path::PathBuf {
    let bin = dir.join("fake-chat-agy");
    std::fs::write(&bin, FAKE_CHAT_ACP_PYTHON).expect("write fake agy");
    let mut perms = std::fs::metadata(&bin).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&bin, perms).expect("chmod");
    bin
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = match body {
        Some(json_body) => Request::builder()
            .method(method)
            .uri(path)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&json_body).expect("json")))
            .expect("req"),
        None => Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .expect("req"),
    };
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    let parsed = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, parsed)
}

#[tokio::test]
async fn antigravity_acp_models_visibility_selection_and_chat_turn() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let bin = write_fake_chat_agy(tmp.path());

    let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
    cfg.configured_binary = Some(bin);
    cfg.user_home = Some(tmp.path().to_path_buf());
    let acp = Arc::new(AntigravityAcpManager::new(cfg));

    let store = Arc::new(
        Store::open(&tmp.path().join("db.sqlite"))
            .await
            .expect("db"),
    );
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(&repo)
                .with_env(
                    "OPENCODE_CONFIG",
                    repo.join("missing.json").display().to_string(),
                )
                .with_env("OPENCODE_CONFIG_CONTENT", "{}"),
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

    verify_visibility_and_registry(&app, &acp).await;
    verify_chat_turn_delegation(&app).await;
    verify_integration_and_quotas(&app).await;
    acp.shutdown().await;
}

async fn verify_visibility_and_registry(app: &Router, acp: &AntigravityAcpManager) {
    // 1. Signed-out: antigravity-acp must not appear in connected /api/provider or /api/model.
    let (st, provs) = call(app, Method::GET, "/api/provider", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !provs["data"]
            .as_array()
            .expect("array")
            .iter()
            .any(|p| p["id"] == "antigravity-acp")
    );
    let (st, mods) = call(app, Method::GET, "/api/model", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !mods["data"]
            .as_array()
            .expect("array")
            .iter()
            .any(|m| m["id"] == "gemini-4-hydrogen")
    );

    // 2. Signed-in: gemini-4-hydrogen appears cleanly in /api/provider, /api/model, /api/models/registry.
    std::fs::create_dir_all(&acp.profile().acp_dir).expect("acp dir");
    std::fs::write(&acp.profile().token_path, "{}").expect("token");

    let (st, provs) = call(app, Method::GET, "/api/provider", None).await;
    assert_eq!(st, StatusCode::OK);
    let acp_prov = provs["data"]
        .as_array()
        .expect("array")
        .iter()
        .find(|p| p["id"] == "antigravity-acp")
        .expect("antigravity-acp provider connected");
    assert_eq!(acp_prov["canonical"], "google");

    let (st, mods) = call(app, Method::GET, "/api/model", None).await;
    assert_eq!(st, StatusCode::OK);
    let hydrogen = mods["data"]
        .as_array()
        .expect("array")
        .iter()
        .find(|m| m["providerID"] == "antigravity-acp" && m["id"] == "gemini-4-hydrogen")
        .expect("gemini-4-hydrogen exposed when signed in");
    assert_eq!(hydrogen["name"], "Gemini 4 Hydrogen");

    // 3. models.hidden toggle works via PUT /api/config/models.
    let (st, reg_put) = call(
        app,
        Method::PUT,
        "/api/config/models",
        Some(json!({ "hidden": ["antigravity-acp/gemini-4-hydrogen"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reg_put:?}");
    let hidden_entry = reg_put["data"]["models"]
        .as_array()
        .expect("models")
        .iter()
        .find(|m| m["providerID"] == "antigravity-acp" && m["id"] == "gemini-4-hydrogen")
        .expect("registry entry");
    assert_eq!(hidden_entry["visible"], false);

    let (st, _) = call(
        app,
        Method::PUT,
        "/api/config/models",
        Some(json!({ "hidden": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

async fn verify_chat_turn_delegation(app: &Router) {
    // 4. Create Chat session, select antigravity-acp/gemini-4-hydrogen#xhigh, send prompt & wait.
    let (st, ses) = call(app, Method::POST, "/api/session", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{ses:?}");
    let sid = ses["data"]["id"].as_str().expect("sid").to_owned();

    let (st, sel) = call(
        app,
        Method::POST,
        &format!("/api/session/{sid}/model"),
        Some(json!({
            "model": {
                "providerID": "antigravity-acp",
                "id": "gemini-4-hydrogen",
                "variant": "xhigh"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{sel:?}");

    let (st, pr) = call(
        app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Inspect Cargo workspace with Hydrogen" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pr:?}");

    let (st, w) = call(
        app,
        Method::POST,
        &format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{w:?}");

    let (st, msgs) = call(
        app,
        Method::GET,
        &format!("/api/session/{sid}/message?order=asc"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{msgs:?}");
    let assistant = msgs["data"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["type"] == "assistant")
        .expect("assistant message");
    let content = assistant["content"].as_array().expect("parts");
    assert!(
        content
            .iter()
            .any(|p| p["type"] == "reasoning" && p["text"] == "Thinking deeply... "),
        "missing reasoning part: {content:?}"
    );
    assert!(
        content
            .iter()
            .any(|p| p["type"] == "tool" && p["id"] == "tc_read_1"),
        "missing tool part: {content:?}"
    );
    assert!(
        content
            .iter()
            .any(|p| p["type"] == "text" && p["text"] == "Hydrogen reply (gemini-4-hydrogen-xhigh)"),
        "missing selected-model reply: {content:?}"
    );

    let (st, updated_ses) = call(app, Method::GET, &format!("/api/session/{sid}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        updated_ses["data"]["metadata"]["acpSessionID"],
        "sess_chat_1"
    );
    assert_eq!(
        updated_ses["data"]["title"],
        "Inspect Cargo workspace with Hydrogen"
    );
}

async fn verify_integration_and_quotas(app: &Router) {
    // 5. Verify `/api/integration` keeps ACP metadata (`tosSafe`, `controlPlaneRoute`, OAuth + key methods)
    //    and `/api/quotas` does not duplicate `"antigravity-acp"`.
    let (st, ints) = call(app, Method::GET, "/api/integration", None).await;
    assert_eq!(st, StatusCode::OK, "{ints:?}");
    let acp_int = ints["data"]
        .as_array()
        .expect("integration list")
        .iter()
        .find(|row| row["id"] == "antigravity-acp")
        .expect("antigravity-acp integration present");
    assert_eq!(acp_int["metadata"]["tosSafe"], true);
    assert_eq!(
        acp_int["metadata"]["controlPlaneRoute"],
        "/api/antigravity/acp"
    );
    assert!(
        acp_int["methods"]
            .as_array()
            .expect("methods")
            .iter()
            .any(|m| m["type"] == "oauth"),
        "ACP oauth method must not be shadowed: {acp_int:?}"
    );

    let (st, quotas) = call(app, Method::GET, "/api/quotas", None).await;
    assert_eq!(st, StatusCode::OK, "{quotas:?}");
    let acp_quota_count = quotas["data"]["providers"]
        .as_array()
        .expect("quotas providers")
        .iter()
        .filter(|entry| entry["providerID"] == "antigravity-acp")
        .count();
    assert_eq!(
        acp_quota_count, 1,
        "antigravity-acp must appear once in /api/quotas"
    );
}
