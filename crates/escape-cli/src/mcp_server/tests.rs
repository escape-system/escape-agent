use escape_tools::sandbox::ShellSandboxMode;
use rmcp::ServerHandler;
use serde_json::{Map, Value, json};

use super::bridge::RuntimeBridgeClient;
use super::server::EscapeMcpServer;

use crate::cli::McpOptions;

#[test]
fn read_only_mode_exposes_only_safe_inspection_tools() {
    let dir = tempfile::tempdir().unwrap();
    let server = EscapeMcpServer::new(dir.path().to_path_buf(), true, ShellSandboxMode::Auto);
    let names: Vec<String> = server
        .mcp_tools()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect();
    assert_eq!(names, vec!["code_intel", "glob", "grep", "read"]);
    assert!(server.get_tool("write").is_none());
    assert!(server.get_tool("shell").is_none());
    assert!(server.get_tool("key_health").is_none());
}

#[tokio::test]
async fn mcp_read_executes_inside_workspace_blocks_escapes_and_redacts_secrets() {
    let ws = tempfile::tempdir().unwrap();
    let secret_file = ws.path().join("notes.txt");
    std::fs::write(&secret_file, "ok line\ntoken=[REDACTED_SECRET]\n").unwrap();

    let server = EscapeMcpServer::new(ws.path().to_path_buf(), true, ShellSandboxMode::Auto);

    let mut args = Map::new();
    args.insert("path".to_owned(), Value::String("notes.txt".to_owned()));
    let res = server.execute_tool("read", args).await.expect("read ok");
    assert_eq!(res.is_error, Some(false));
    let json = serde_json::to_string(&res.content).unwrap();
    assert!(json.contains("ok line"));
    assert!(!json.contains("AIzaSyDummy"));
    assert!(json.contains("[REDACTED_SECRET]"));

    // Path escape outside workspace is rejected cleanly.
    let mut escape = Map::new();
    escape.insert(
        "path".to_owned(),
        Value::String("../../etc/passwd".to_owned()),
    );
    let blocked = server
        .execute_tool("read", escape)
        .await
        .expect("tool error");
    assert_eq!(blocked.is_error, Some(true));

    // Write tools are invalid_params in --read-only mode.
    let denied = server.execute_tool("write", Map::new()).await;
    assert!(denied.is_err());
}

#[test]
fn no_direct_tools_removes_all_local_workspace_tools() {
    let dir = tempfile::tempdir().unwrap();
    let server = EscapeMcpServer::with_options(
        dir.path().to_path_buf(),
        false,
        true,
        ShellSandboxMode::Auto,
        None,
    );
    assert!(server.mcp_tools().is_empty());
    assert!(server.get_tool("read").is_none());
    assert!(server.get_tool("shell").is_none());
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One linear bridge scenario: mock serve, discover, then call.
async fn runtime_bridge_client_lists_and_calls_tools_with_redaction() {
    use axum::extract::Query;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};

    let ws = tempfile::tempdir().unwrap();
    let bridge_file = ws.path().join("bridge.json");

    let app = axum::Router::new()
        .route(
            "/api/experimental/mcp/tools",
            get(
                |headers: HeaderMap,
                 Query(q): Query<std::collections::BTreeMap<String, String>>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != "Bearer br_secret_123" {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({ "error": "unauth" })),
                        );
                    }
                    assert_eq!(q.get("sessionID").map(String::as_str), Some("ses_test_1"));
                    assert_eq!(q.get("directTools").map(String::as_str), Some("true"));
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "data": {
                                "tools": [{
                                    "name": "subagent",
                                    "description": "Delegate to organizer or worker",
                                    "parameters": { "type": "object" }
                                }]
                            }
                        })),
                    )
                },
            ),
        )
        .route(
            "/api/experimental/mcp/tools/call",
            post(|axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(body["sessionID"], "ses_test_1");
                assert_eq!(body["directTools"], true);
                assert_eq!(body["name"], "subagent");
                assert_eq!(body["arguments"]["agent"], "organizer");
                axum::Json(json!({
                    "data": {
                        "isError": false,
                        "output": "spawned organizer key=[REDACTED_SECRET]"
                    }
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    std::fs::write(
        &bridge_file,
        serde_json::to_string(&json!({
            "url": format!("http://127.0.0.1:{port}"),
            "token": "br_secret_123"
        }))
        .unwrap(),
    )
    .unwrap();

    let opts = McpOptions {
        directory: Some(ws.path().to_path_buf()),
        read_only: false,
        no_direct_tools: true,
        session: Some("ses_test_1".to_owned()),
        bridge_file: Some(bridge_file),
        server_url: None,
        sandbox: "off".to_owned(),
    };
    let bridge = RuntimeBridgeClient::from_options(&opts)
        .expect("resolve bridge")
        .expect("some bridge");
    let server = EscapeMcpServer::with_options(
        ws.path().to_path_buf(),
        false,
        true,
        ShellSandboxMode::Off,
        Some(bridge),
    );
    let tools = server.list_tools_live().await.expect("list live");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(names, vec!["subagent"]);

    let res = server
        .bridge
        .as_ref()
        .unwrap()
        .call_tool(
            "subagent",
            serde_json::from_value(json!({ "agent": "organizer" })).unwrap(),
        )
        .await
        .expect("call ok");
    assert_eq!(res.is_error, Some(false));
    let rendered = serde_json::to_string(&res.content).unwrap();
    assert!(rendered.contains("spawned organizer"));
    assert!(!rendered.contains("AIzaSyDummy"));
    assert!(rendered.contains("[REDACTED_SECRET]"));
}

#[tokio::test]
async fn bridge_only_mode_leaves_local_registry_empty_and_merges_bridged_workspace_tools() {
    use axum::extract::Query;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};

    let ws = tempfile::tempdir().unwrap();
    let bridge_file = ws.path().join("bridge.json");

    let app = axum::Router::new()
        .route(
            "/api/experimental/mcp/tools",
            get(
                |headers: HeaderMap,
                 Query(q): Query<std::collections::BTreeMap<String, String>>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != "Bearer br_bridge_only" {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({ "error": "unauth" })),
                        );
                    }
                    assert_eq!(
                        q.get("sessionID").map(String::as_str),
                        Some("ses_bridge_only")
                    );
                    assert_eq!(q.get("directTools").map(String::as_str), Some("true"));
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "data": {
                                "tools": [
                                    {
                                        "name": "read",
                                        "description": "Read a file",
                                        "parameters": { "type": "object" }
                                    },
                                    {
                                        "name": "write",
                                        "description": "Write a file",
                                        "parameters": { "type": "object" }
                                    },
                                    {
                                        "name": "subagent",
                                        "description": "Delegate",
                                        "parameters": { "type": "object" }
                                    }
                                ]
                            }
                        })),
                    )
                },
            ),
        )
        .route(
            "/api/experimental/mcp/tools/call",
            post(|axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(body["sessionID"], "ses_bridge_only");
                assert_eq!(body["directTools"], true);
                assert_eq!(body["name"], "write");
                assert_eq!(body["arguments"]["path"], "bridged.txt");
                assert_eq!(body["arguments"]["content"], "via bridge");
                axum::Json(json!({
                    "data": {
                        "isError": false,
                        "output": "wrote bridged.txt"
                    }
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    std::fs::write(
        &bridge_file,
        serde_json::to_string(&json!({
            "url": format!("http://127.0.0.1:{port}"),
            "token": "br_bridge_only"
        }))
        .unwrap(),
    )
    .unwrap();

    let opts = McpOptions {
        directory: Some(ws.path().to_path_buf()),
        read_only: false,
        no_direct_tools: true,
        session: Some("ses_bridge_only".to_owned()),
        bridge_file: Some(bridge_file),
        server_url: None,
        sandbox: "off".to_owned(),
    };
    let bridge = RuntimeBridgeClient::from_options(&opts)
        .expect("resolve bridge")
        .expect("some bridge");
    let server = EscapeMcpServer::with_options(
        ws.path().to_path_buf(),
        false,
        true,
        ShellSandboxMode::Off,
        Some(bridge),
    );

    // Local stdio registry is truly empty in --no-direct-tools mode.
    assert!(server.mcp_tools().is_empty());
    assert!(server.execute_tool("read", Map::new()).await.is_err());
    assert!(server.execute_tool("write", Map::new()).await.is_err());

    // Bridge tools (including workspace direct tools) are merged into the MCP list.
    let tools = server.list_tools_live().await.expect("list live");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(names, vec!["read", "subagent", "write"]);
    assert!(server.get_tool("read").is_some());
    assert!(server.get_tool("write").is_some());

    // A bridged workspace tool call executes through the runtime bridge.
    let res = server
        .bridge
        .as_ref()
        .unwrap()
        .call_tool(
            "write",
            serde_json::from_value(json!({
                "path": "bridged.txt",
                "content": "via bridge"
            }))
            .unwrap(),
        )
        .await
        .expect("bridge call ok");
    assert_eq!(res.is_error, Some(false));
    let rendered = serde_json::to_string(&res.content).unwrap();
    assert!(rendered.contains("wrote bridged.txt"), "{rendered}");
    assert!(
        !ws.path().join("bridged.txt").exists(),
        "bridge-only local process must not write directly to the workspace"
    );
}

#[tokio::test]
async fn runtime_bridge_client_blocks_protected_secrets_before_http() {
    let ws = tempfile::tempdir().unwrap();
    let opts = McpOptions {
        directory: Some(ws.path().to_path_buf()),
        read_only: false,
        no_direct_tools: true,
        session: Some("ses_test_guard".to_owned()),
        bridge_file: None,
        server_url: Some("http://127.0.0.1:9".to_owned()),
        sandbox: "off".to_owned(),
    };
    let bridge = RuntimeBridgeClient::from_options(&opts)
        .expect("resolve bridge")
        .expect("some bridge");
    let blocked = bridge
        .call_tool(
            "read",
            serde_json::from_value(json!({ "path": "/home/user/.ssh/id_rsa" })).unwrap(),
        )
        .await
        .expect("guard returns tool error");
    assert_eq!(blocked.is_error, Some(true));
    let blocked_msg = serde_json::to_string(&blocked.content).unwrap();
    assert!(
        blocked_msg.contains("protected") || blocked_msg.contains("secret"),
        "expected secret guard refusal: {blocked_msg}"
    );
}
