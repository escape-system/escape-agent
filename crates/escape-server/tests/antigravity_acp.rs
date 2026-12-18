//! End-to-end HTTP + SSE tests for `/api/antigravity/acp/*` routes,
//! `/api/integration` visibility, and `/api/quotas` ACP usage projection.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
use escape_server::data::antigravity_acp::spawn_bus_bridge;
use escape_server::{AppState, router};
use escape_store::Store;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

const FAKE_ACP_PYTHON: &str = r#"#!/usr/bin/env python3
import json, sys, os

args = sys.argv[1:]
if "--version" in args:
    print("1.5.22")
    sys.exit(0)
if args and args[0] == "usage":
    print(json.dumps({
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [{
                    "name": "Gemini",
                    "buckets": [
                        {"id": "g-5h", "window": "5h", "remaining_fraction": 0.75, "reset_time": "2026-06-01T15:00:00Z"}
                    ]
                }]
            }
        }
    }))
    sys.exit(0)
if "--login" in args:
    print("To sign in, visit: https://accounts.google.com/o/oauth2/auth?response_type=code&state=s1&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback", flush=True)
    _ = sys.stdin.readline()
    sys.exit(0)

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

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
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
                    "auth": {"logout": {}}
                },
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.22"},
                "authMethods": [{"id": "oauth-personal", "name": "Google account"}]
            }
        })
    elif method == "session/new" and mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "sess_http_1"}})
    elif method in ("session/set_mode", "session/close", "logout") and mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/list" and mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessions": [{"sessionId": "sess_http_1", "cwd": "."}]}})
    elif method == "session/prompt" and mid is not None:
        sid = params.get("sessionId")
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc_1",
                    "title": "Run update_steps",
                    "kind": "other",
                    "status": "completed",
                    "rawInput": {"steps": [{"title": "Build API", "status": "in_progress"}]}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "id": 9001,
            "method": "session/request_permission",
            "params": {
                "sessionId": sid,
                "toolCall": {"toolCallId": "call_cmd", "title": "Run check", "kind": "execute", "rawInput": {"CommandLine": "cargo check"}},
                "options": [{"optionId": "allow-once", "name": "Allow", "kind": "allow_once"}]
            }
        })
        for rline in sys.stdin:
            rmsg = json.loads(rline)
            if rmsg.get("id") == 9001:
                break
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "not found"}})
"#;

fn write_fake_agy(dir: &Path) -> std::path::PathBuf {
    let bin = dir.join("fake-agy");
    std::fs::write(&bin, FAKE_ACP_PYTHON).expect("write fake agy");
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
async fn server_routes_manage_sessions_permissions_bus_integration_and_quotas() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let bin = write_fake_agy(tmp.path());

    let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
    cfg.configured_binary = Some(bin);
    cfg.user_home = Some(tmp.path().to_path_buf());
    let acp = Arc::new(AntigravityAcpManager::new(cfg));

    let store = Arc::new(
        Store::open(&tmp.path().join("db.sqlite"))
            .await
            .expect("store"),
    );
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
    let state = AppState::new(info, None, repo.clone())
        .with_store(store)
        .with_antigravity_acp(Arc::clone(&acp));
    let bridge = spawn_bus_bridge(&state).expect("bridge spawned");
    let bus_rx = state.bus().subscribe();
    let pool_bus_rx = state.bus().subscribe();
    let app = router(state);

    let (status, st_body) = call(&app, Method::GET, "/api/antigravity/acp/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(st_body["data"]["available"], true);
    assert_eq!(st_body["data"]["version"], "1.5.22");

    let (int_status, int_body) = call(&app, Method::GET, "/api/integration", None).await;
    assert_eq!(int_status, StatusCode::OK);
    let rows = int_body["data"].as_array().expect("data array");
    assert!(rows.iter().any(|r| r["id"] == "antigravity-acp"));

    verify_prompt_and_bus(&app, &repo, bus_rx).await;
    verify_usage_and_quotas(&app, &acp).await;
    verify_multi_profile_pool(&app, pool_bus_rx).await;

    bridge.abort();
    acp.shutdown().await;
}

async fn verify_prompt_and_bus(
    app: &Router,
    repo: &Path,
    mut bus_rx: tokio::sync::broadcast::Receiver<Arc<escape_types::EventEnvelope>>,
) {
    let (ses_status, ses_body) = call(
        app,
        Method::POST,
        "/api/antigravity/acp/sessions",
        Some(json!({ "cwd": repo.display().to_string(), "modeId": "default" })),
    )
    .await;
    assert_eq!(ses_status, StatusCode::OK);
    let session_id = ses_body["data"]["sessionId"]
        .as_str()
        .expect("sid")
        .to_owned();
    assert_eq!(session_id, "sess_http_1");

    let app_for_prompt = app.clone();
    let sid_clone = session_id.clone();
    let prompt_handle = tokio::spawn(async move {
        call(
            &app_for_prompt,
            Method::POST,
            &format!("/api/antigravity/acp/sessions/{sid_clone}/prompt"),
            Some(json!({ "text": "hello via http" })),
        )
        .await
    });

    let mut req_id = None;
    let mut saw_plan = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while (req_id.is_none() || !saw_plan) && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_secs(3), bus_rx.recv()).await {
            if env.kind == "antigravity.acp.session_update"
                && env.data["update"]["sessionUpdate"] == "plan"
            {
                saw_plan = true;
            }
            if env.kind == "antigravity.acp.permission_requested" {
                assert_eq!(env.data["request"]["command"], "cargo check");
                req_id = env.data["request"]["requestId"].as_str().map(str::to_owned);
            }
        }
    }
    assert!(saw_plan);
    let perm_id = req_id.expect("permission requested over bus");

    let (rep_status, _) = call(
        app,
        Method::POST,
        &format!("/api/antigravity/acp/permissions/{perm_id}/reply"),
        Some(json!({ "optionId": "allow-once" })),
    )
    .await;
    assert_eq!(rep_status, StatusCode::NO_CONTENT);

    let (p_status, p_body) = prompt_handle.await.expect("join prompt");
    assert_eq!(p_status, StatusCode::OK);
    assert_eq!(p_body["data"]["stopReason"], "end_turn");
}

async fn verify_usage_and_quotas(app: &Router, acp: &AntigravityAcpManager) {
    std::fs::create_dir_all(&acp.profile().acp_dir).expect("acp dir");
    std::fs::write(&acp.profile().token_path, "{}").expect("token file");

    let (u_status, u_body) = call(
        app,
        Method::POST,
        "/api/antigravity/acp/usage/refresh",
        None,
    )
    .await;
    assert_eq!(u_status, StatusCode::OK);
    assert_eq!(u_body["data"]["available"], true);
    assert_eq!(u_body["data"]["windows"][0]["used_percent"], 25.0);

    let (q_status, q_body) = call(app, Method::GET, "/api/quotas", None).await;
    assert_eq!(q_status, StatusCode::OK);
    let quota_providers = q_body["data"]["providers"].as_array().expect("providers");
    let acp_quota = quota_providers
        .iter()
        .find(|p| p["providerID"] == "antigravity-acp")
        .expect("antigravity-acp quota entry");
    assert_eq!(acp_quota["windows"][0]["usedPercent"], 25.0);
}

async fn verify_multi_profile_pool(
    app: &Router,
    mut bus_rx: tokio::sync::broadcast::Receiver<Arc<escape_types::EventEnvelope>>,
) {
    let (list_status, list_body) =
        call(app, Method::GET, "/api/antigravity/acp/profiles", None).await;
    assert_eq!(list_status, StatusCode::OK);
    assert_eq!(list_body["data"]["activeProfileId"], "default");
    assert_eq!(list_body["data"]["profiles"].as_array().unwrap().len(), 1);

    let (add_status, add_body) = call(
        app,
        Method::POST,
        "/api/antigravity/acp/profiles",
        Some(json!({ "id": "work", "label": "Work Account" })),
    )
    .await;
    assert_eq!(add_status, StatusCode::OK);
    assert_eq!(add_body["data"]["profiles"].as_array().unwrap().len(), 2);

    let (sel_status, sel_body) = call(
        app,
        Method::POST,
        "/api/antigravity/acp/profiles/work/select",
        None,
    )
    .await;
    assert_eq!(sel_status, StatusCode::OK);
    assert_eq!(sel_body["data"]["activeProfileId"], "work");

    let (st_status, st_body) = call(app, Method::GET, "/api/antigravity/acp/status", None).await;
    assert_eq!(st_status, StatusCode::OK);
    assert_eq!(st_body["data"]["activeProfileId"], "work");
    assert_eq!(st_body["data"]["profiles"].as_array().unwrap().len(), 2);

    let (rot_status, rot_body) = call(
        app,
        Method::POST,
        "/api/antigravity/acp/profiles/rotate",
        None,
    )
    .await;
    assert_eq!(rot_status, StatusCode::OK);
    assert_eq!(rot_body["data"]["activeProfileId"], "default");
    assert_eq!(rot_body["data"]["rotatedToProfile"], "default");

    let mut saw_switched = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !saw_switched && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_secs(2), bus_rx.recv()).await
            && env.kind == "antigravity.acp.profile_switched"
            && env.data["profileID"] == "default"
        {
            saw_switched = true;
        }
    }
    assert!(
        saw_switched,
        "expected antigravity.acp.profile_switched SSE event"
    );

    let (del_status, del_body) = call(
        app,
        Method::DELETE,
        "/api/antigravity/acp/profiles/work",
        None,
    )
    .await;
    assert_eq!(del_status, StatusCode::OK);
    assert_eq!(del_body["data"]["profiles"].as_array().unwrap().len(), 1);
}
