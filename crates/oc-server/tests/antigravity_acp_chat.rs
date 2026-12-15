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
session_seq = 0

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
        session_seq += 1
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": f"sess_chat_{session_seq}", "configOptions": default_options()}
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

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn complex_l4_acp_enforces_orchestration_only_resets_on_flag_change_and_bridges_mcp() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname=\"demo\"\n").expect("cargo");

    let acp_log = tmp.path().join("acp-policy-log.jsonl");
    let fake_bin = tmp.path().join("fake-complex-agy");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys, os

args = sys.argv[1:]
if "--version" in args:
    print("1.5.27")
    sys.exit(0)
if args and args[0] == "usage":
    print(json.dumps({{"status": "SUCCESS", "command": {{"name": "usage", "data": {{"groups": []}}}}}}))
    sys.exit(0)

LOG_PATH = {log_path:?}
session_counter = 0

def log_event(obj):
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_response():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            continue
        return json.loads(line)

def next_options():
    return [{{
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": "gemini-4-hydrogen-xhigh",
        "options": [
            {{"value": "gemini-4-hydrogen-xhigh", "name": "Gemini 4 Hydrogen (XHigh)"}}
        ]
    }}]

while True:
    raw = sys.stdin.readline()
    if not raw:
        break
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method", "")
    mid = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize" and mid is not None:
        send({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{
                    "loadSession": True,
                    "_meta": {{"antigravity": {{"systemPrompt": {{"append": True}}}}}}
                }},
                "agentInfo": {{"name": "Antigravity ACP Server", "version": "1.5.27"}},
                "authMethods": [{{"id": "oauth-personal", "name": "Google account"}}]
            }}
        }})
    elif method == "session/new" and mid is not None:
        session_counter += 1
        sid = f"sess_complex_{{session_counter}}"
        log_event({{"event": "session/new", "sid": sid, "params": params}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": sid, "configOptions": next_options()}}}})
    elif method in ("session/set_config_option", "session/set_mode", "session/close") and mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"configOptions": next_options()}} if method == "session/set_config_option" else {{}}}})
    elif method == "session/prompt" and mid is not None:
        sid = params.get("sessionId")
        prompt_text = ""
        for blk in params.get("prompt") or []:
            if blk.get("type") == "text":
                prompt_text += blk.get("text", "")
        log_event({{"event": "session/prompt", "sid": sid, "prompt": prompt_text}})

        if sid == "sess_complex_2":
            # 1) Try native fs/read_text_file -> must be rejected by Complex Mode root policy!
            send({{
                "jsonrpc": "2.0",
                "id": 9001,
                "method": "fs/read_text_file",
                "params": {{"path": "Cargo.toml"}}
            }})
            fs_resp = read_response()
            log_event({{"event": "fs_read_resp", "resp": fs_resp}})

            # 2) Try native run_command permission -> must be rejected even with auto-allow!
            send({{
                "jsonrpc": "2.0",
                "id": 9002,
                "method": "session/request_permission",
                "params": {{
                    "sessionId": sid,
                    "toolCall": {{
                        "toolCallId": "tc_native_cmd",
                        "title": "Run shell command",
                        "kind": "execute",
                        "rawInput": {{"CommandLine": "git status"}}
                    }},
                    "options": [
                        {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                        {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}}
                    ]
                }}
            }})
            cmd_perm = read_response()
            log_event({{"event": "cmd_perm_resp", "resp": cmd_perm}})

            # 3) Request permission for escape-agent-orchestrator MCP subagent -> must be allowed!
            send({{
                "jsonrpc": "2.0",
                "id": 9003,
                "method": "session/request_permission",
                "params": {{
                    "sessionId": sid,
                    "toolCall": {{
                        "toolCallId": "tc_subagent_mcp",
                        "title": "Call subagent",
                        "kind": "other",
                        "rawInput": {{
                            "ServerName": "escape-agent-orchestrator",
                            "ToolName": "subagent",
                            "Arguments": {{"agent": "organizer", "description": "Investigate ticks", "prompt": "Audit"}}
                        }}
                    }},
                    "options": [
                        {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                        {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}}
                    ]
                }}
            }})
            mcp_perm = read_response()
            log_event({{"event": "mcp_perm_resp", "resp": mcp_perm}})

            # Emit unwrapped proxied MCP subagent tool_call
            send({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc_subagent_mcp",
                        "name": "Run subagent",
                        "title": "Run subagent",
                        "status": "completed",
                        "rawInput": {{
                            "ServerName": "escape-agent-orchestrator",
                            "ToolName": "subagent",
                            "Arguments": {{"agent": "organizer", "description": "Investigate ticks", "prompt": "Audit"}}
                        }},
                        "rawOutput": {{"text": "organizer spawned"}}
                    }}
                }}
            }})

        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": f"Done {{sid}}"}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
    elif mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32601, "message": "not found"}}}})
"#,
        log_path = acp_log.display()
    );
    std::fs::write(&fake_bin, script).expect("write fake complex agy");
    let mut perms = std::fs::metadata(&fake_bin).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_bin, perms).expect("chmod");

    let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
    cfg.configured_binary = Some(fake_bin);
    cfg.mcp_bridge_exe = Some(repo.join("opencode-dummy"));
    cfg.user_home = Some(tmp.path().to_path_buf());
    let acp = Arc::new(AntigravityAcpManager::new(cfg));
    acp.set_mcp_bridge(oc_antigravity::acp::AcpMcpBridgeTarget {
        bridge_file: Some(tmp.path().join("bridge.json")),
        server_url: Some("http://127.0.0.1:8788".to_owned()),
        bearer_token: Some("tok_test".to_owned()),
    });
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
    let base_state = AppState::new(info, Some("secret-pass".to_owned()), repo.clone())
        .with_store(Arc::clone(&store))
        .with_config(Arc::clone(&config))
        .with_catalog(Arc::clone(&catalog))
        .with_antigravity_acp(Arc::clone(&acp));
    let bridge_token = base_state.mcp_bridge_token().to_owned();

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

    let call_auth = |method: Method, path: String, body: Option<Value>, bearer: Option<String>| {
        let app = app.clone();
        async move {
            let mut builder = Request::builder().method(method).uri(path);
            if let Some(tok) = bearer {
                builder = builder.header("authorization", format!("Bearer {tok}"));
            } else {
                use base64::Engine as _;
                let encoded =
                    base64::engine::general_purpose::STANDARD.encode("opencode:secret-pass");
                builder = builder.header("authorization", format!("Basic {encoded}"));
            }
            let req = match body {
                Some(json_body) => builder
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&json_body).expect("json")))
                    .expect("req"),
                None => builder.body(Body::empty()).expect("req"),
            };
            let resp = app.oneshot(req).await.expect("oneshot");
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
    };

    // Bearer bridge token cannot access normal /api/session routes, only /api/experimental/mcp/*.
    let (st, _) = call_auth(
        Method::GET,
        "/api/session".to_owned(),
        None,
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Create a Basic-mode ACP session with agent="heavy".
    let (st, ses) = call_auth(
        Method::POST,
        "/api/session".to_owned(),
        Some(json!({ "agent": "heavy" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ses:?}");
    let sid = ses["data"]["id"].as_str().expect("sid").to_owned();

    let (st, _) = call_auth(
        Method::POST,
        format!("/api/session/{sid}/model"),
        Some(json!({
            "model": { "providerID": "antigravity-acp", "id": "gemini-4-hydrogen", "variant": "xhigh" }
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Turn 1 (Basic mode) -> creates sess_complex_1 with escape-agent MCP (not orchestrator-only).
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Hello in basic mode" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Toggle Complex L4 mid-session!
    let (st, put_flags) = call_auth(
        Method::PUT,
        format!("/api/session/{sid}/flags"),
        Some(json!({
            "complex": { "enabled": true, "level": 4 },
            "heavy": { "enabled": true, "primary": true }
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put_flags:?}");
    assert_eq!(put_flags["data"]["effective"]["restrictsRootTools"], true);

    // Verify /api/experimental/mcp/tools with bearer bridge token under Complex L4:
    let (st, mcp_tools) = call_auth(
        Method::GET,
        format!("/api/experimental/mcp/tools?sessionID={sid}&directTools=false"),
        None,
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{mcp_tools:?}");
    let names: Vec<&str> = mcp_tools["data"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"subagent"), "missing subagent: {names:?}");
    assert!(names.contains(&"roster"), "missing roster: {names:?}");
    assert!(
        names.contains(&"key_health"),
        "missing key_health: {names:?}"
    );
    assert!(!names.contains(&"shell"), "shell must be hidden: {names:?}");
    assert!(!names.contains(&"read"), "read must be hidden: {names:?}");
    assert!(!names.contains(&"lane"), "lane must be hidden: {names:?}");

    // Direct tool call via bridge is rejected cleanly with Complex Level 4 message.
    let (st, shell_call) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": true,
            "name": "shell",
            "arguments": { "command": "ls" }
        })),
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{shell_call:?}");
    assert_eq!(shell_call["data"]["isError"], true);
    assert!(
        shell_call["data"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("Complex Level 4"),
        "{shell_call:?}"
    );

    // Bridge key_health receives live KeyHealthSource (surfaces antigravity-acp profile).
    let (st, kh_call) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": false,
            "name": "key_health",
            "arguments": { "include_models": false }
        })),
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{kh_call:?}");
    assert_eq!(kh_call["data"]["isError"], false, "{kh_call:?}");
    assert!(
        kh_call["data"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("antigravity-acp"),
        "{kh_call:?}"
    );

    // Turn 2 (Complex L4) -> must reset ACP session to sess_complex_2, include Complex L4 instructions,
    // use escape-agent-orchestrator MCP with --no-direct-tools, deny fs/read_text_file & run_command,
    // allow MCP subagent, and unwrap proxied tool name!
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Fix candle tick volatility bug" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Inspect recorded ACP log
    let log_text = std::fs::read_to_string(&acp_log).expect("read acp log");
    let events: Vec<Value> = log_text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("json line"))
        .collect();

    let new_sessions: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "session/new")
        .collect();
    assert_eq!(
        new_sessions.len(),
        2,
        "flag change from Basic to Complex L4 must reset ACP session cleanly: {events:?}"
    );
    let sess1 = new_sessions[0];
    let sess2 = new_sessions[1];
    assert_eq!(sess1["params"]["mcpServers"][0]["name"], "escape-agent");
    assert_eq!(
        sess2["params"]["mcpServers"][0]["name"],
        "escape-agent-orchestrator"
    );
    let sess2_args: Vec<&str> = sess2["params"]["mcpServers"][0]["args"]
        .as_array()
        .expect("args")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(sess2_args.contains(&"--no-direct-tools"), "{sess2_args:?}");
    assert!(sess2_args.contains(&"--session"), "{sess2_args:?}");
    assert!(sess2_args.contains(&sid.as_str()), "{sess2_args:?}");

    let sys2 = sess2["params"]["_meta"]["antigravity"]["systemPrompt"]["append"]
        .as_str()
        .expect("systemPrompt.append on sess_2");
    assert!(sys2.contains("Complex Level 4"), "{sys2}");
    assert!(sys2.contains("organizer"), "{sys2}");
    assert!(sys2.contains("escape-agent-orchestrator"), "{sys2}");

    let prompt2 = events
        .iter()
        .find(|e| e["event"] == "session/prompt" && e["sid"] == "sess_complex_2")
        .expect("prompt 2")["prompt"]
        .as_str()
        .expect("prompt text");
    assert!(
        prompt2.contains("<conversation_history>") && prompt2.contains("Hello in basic mode"),
        "reset ACP session must keep prior conversation summary: {prompt2}"
    );

    // fs/read_text_file blocked on root Complex L4 turn
    let fs_resp = events
        .iter()
        .find(|e| e["event"] == "fs_read_resp")
        .expect("fs_read_resp");
    assert!(
        fs_resp["resp"]["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("Complex Mode root delegation policy"),
        "{fs_resp:?}"
    );

    // native run_command rejected even though permission_auto_allow is true
    let cmd_perm = events
        .iter()
        .find(|e| e["event"] == "cmd_perm_resp")
        .expect("cmd_perm_resp");
    assert_eq!(
        cmd_perm["resp"]["result"]["outcome"]["optionId"], "reject_once",
        "{cmd_perm:?}"
    );

    // MCP subagent permission allowed cleanly
    let mcp_perm = events
        .iter()
        .find(|e| e["event"] == "mcp_perm_resp")
        .expect("mcp_perm_resp");
    assert_eq!(
        mcp_perm["resp"]["result"]["outcome"]["optionId"], "allow_once",
        "{mcp_perm:?}"
    );

    // Assistant transcript recorded unwrapped tool name "subagent" with organizer input
    let (st, msgs) = call_auth(
        Method::GET,
        format!("/api/session/{sid}/message?order=asc"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let last_assistant = msgs["data"]
        .as_array()
        .expect("msgs")
        .iter()
        .rfind(|m| m["type"] == "assistant")
        .expect("assistant");
    let subagent_part = last_assistant["content"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|p| p["type"] == "tool" && p["id"] == "tc_subagent_mcp")
        .expect("unwrapped subagent tool part");
    assert_eq!(subagent_part["name"], "subagent", "{subagent_part:?}");
    assert_eq!(
        subagent_part["state"]["input"]["agent"], "organizer",
        "{subagent_part:?}"
    );

    acp.shutdown().await;
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn acp_falls_back_to_system_instructions_and_guards_sync_subagent_deadlock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");

    let acp_log = tmp.path().join("acp-fallback-log.jsonl");
    let fake_bin = tmp.path().join("fake-fallback-agy");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

args = sys.argv[1:]
if "--version" in args:
    print("1.5.27")
    sys.exit(0)
if args and args[0] == "usage":
    print(json.dumps({{"status": "SUCCESS", "command": {{"name": "usage", "data": {{"groups": []}}}}}}))
    sys.exit(0)

LOG_PATH = {log_path:?}

def log_event(obj):
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method", "")
    mid = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize" and mid is not None:
        # Deliberately omit _meta.antigravity.systemPrompt.append to test fallback
        send({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{"loadSession": True}},
                "agentInfo": {{"name": "Antigravity ACP Server", "version": "1.5.27"}},
                "authMethods": [{{"id": "oauth-personal", "name": "Google account"}}]
            }}
        }})
    elif method == "session/new" and mid is not None:
        log_event({{"event": "session/new", "params": params}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": "sess_fb_1", "configOptions": []}}}})
    elif method in ("session/set_config_option", "session/set_mode", "session/close", "session/set_model") and mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "result": {{}}}})
    elif method == "session/prompt" and mid is not None:
        sid = params.get("sessionId")
        prompt_text = ""
        for blk in params.get("prompt") or []:
            if blk.get("type") == "text":
                prompt_text += blk.get("text", "")
        log_event({{"event": "session/prompt", "sid": sid, "prompt": prompt_text}})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": "Fallback ok"}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
    elif mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32601, "message": "not found"}}}})
"#,
        log_path = acp_log.display()
    );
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
    let sig1 = updated_ses["data"]["metadata"]["acpPolicySignature"]
        .as_str()
        .expect("acpPolicySignature recorded");
    assert!(
        sig1.contains("agent=engineer") && sig1.contains("complex=false"),
        "unexpected initial acpPolicySignature: {sig1}"
    );
    assert_eq!(
        updated_ses["data"]["title"],
        "Inspect Cargo workspace with Hydrogen"
    );
    verify_policy_signature_reset(app, &sid).await;
}

async fn verify_policy_signature_reset(app: &Router, sid: &str) {
    // Changing SessionFlags (complex level 2) updates acpPolicySignature and opens a fresh ACP session.
    let (st, fl) = call(
        app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "complex": { "enabled": true, "level": 2 } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{fl:?}");

    let (st, pr2) = call(
        app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Coordinate under complex level 2" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pr2:?}");
    let (st, w2) = call(
        app,
        Method::POST,
        &format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{w2:?}");

    let (st, updated_ses2) = call(app, Method::GET, &format!("/api/session/{sid}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        updated_ses2["data"]["metadata"]["acpSessionID"],
        "sess_chat_2"
    );
    let sig2 = updated_ses2["data"]["metadata"]["acpPolicySignature"]
        .as_str()
        .expect("updated acpPolicySignature recorded");
    assert!(
        sig2.contains("complex=true:2") && sig2.contains("restrict=true"),
        "unexpected complex acpPolicySignature: {sig2}"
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
