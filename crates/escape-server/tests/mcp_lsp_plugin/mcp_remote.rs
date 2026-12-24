use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::Json as AxumJson;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use escape_mcp::McpConfig;
use escape_server::data::mcp::McpManager;
use escape_server::data::mcp_tools::{McpToolAdapter, McpToolProvider};
use escape_server::router;
use escape_tools::{Tool, ToolContext};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::support::{call, state};

// ---- fake streamable-HTTP MCP server -------------------------------------

fn fake_initialize() -> Value {
    json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {
            "tools": {"listChanged": false},
            "resources": {"listChanged": false}
        },
        "serverInfo": {"name": "fake-http", "version": "1.0.0"}
    })
}

fn fake_tools() -> Value {
    json!({
        "tools": [
            {
                "name": "echo",
                "description": "Echo the value",
                "inputSchema": {
                    "type": "object",
                    "properties": {"value": {"type": "string"}}
                }
            },
            {
                "name": "media",
                "description": "Return media",
                "inputSchema": {"type": "object", "properties": {}}
            }
        ]
    })
}

async fn fake_mcp_post(AxumJson(body): AxumJson<Value>) -> Response {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let result = match method {
        "initialize" => Some(fake_initialize()),
        "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
        "tools/list" => Some(fake_tools()),
        "tools/call" => {
            let name = body
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if name == "echo" {
                Some(json!({"content": [{"type": "text", "text": "echo-ok"}]}))
            } else {
                Some(json!({
                    "content": [
                        {"type": "text", "text": "part"},
                        {"type": "image", "data": "aW1n", "mimeType": "image/png"}
                    ],
                    "structuredContent": {"answer": 42}
                }))
            }
        }
        "resources/list" => Some(json!({
            "resources": [{"name": "r1", "uri": "file:///r1", "mimeType": "text/plain"}]
        })),
        "resources/templates/list" => Some(json!({"resourceTemplates": []})),
        other => {
            return AxumJson(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("unknown {other}")}
            }))
            .into_response();
        }
    };
    AxumJson(json!({"jsonrpc": "2.0", "id": id, "result": result.unwrap()})).into_response()
}

async fn spawn_fake_mcp() -> String {
    let app = Router::new().route("/mcp", post(fake_mcp_post));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}/mcp")
}

fn remote_manager(url: &str, config_dir: &Path) -> McpManager {
    let config = McpConfig::from_value(&json!({
        "servers": {"remote": {"type": "remote", "url": url}}
    }))
    .unwrap();
    McpManager::new(config, std::env::temp_dir()).with_config_dir(config_dir)
}

#[tokio::test]
async fn mcp_connect_disconnect_204_status_and_catalogs() {
    let workspace = tempfile::tempdir().unwrap();
    let url = spawn_fake_mcp().await;
    let state = state(workspace.path()).with_mcp(Arc::new(remote_manager(&url, workspace.path())));
    let mut events = state.bus().subscribe();
    let app = router(state);

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/mcp/remote/connect",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none(), "204 carries no body");

    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("status event")
        .expect("event");
    assert_eq!(event.kind, "mcp.status.changed");
    assert_eq!(event.data["server"], "remote");
    assert_eq!(event.data["status"], "connected");
    assert_eq!(
        event.location.as_ref().map(|loc| loc.directory.as_str()),
        Some(workspace.path().to_string_lossy().as_ref())
    );

    let (status, value) = call(&app, Method::GET, "/api/mcp", None).await;
    assert_eq!(status, StatusCode::OK);
    let row = &value.unwrap()["data"][0];
    assert_eq!(row["status"], "connected");
    assert_eq!(row["tools"], 2);
    assert_eq!(row["resources"], 1);

    let (status, value) = call(&app, Method::GET, "/api/mcp/resource", None).await;
    assert_eq!(status, StatusCode::OK);
    let data = &value.unwrap()["data"];
    let resources = data["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["server"], "remote");
    assert_eq!(resources[0]["uri"], "file:///r1");
    assert_eq!(data["templates"].as_array().unwrap().len(), 0);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/experimental/mcp/remote/disconnect",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("status event")
        .expect("event");
    assert_eq!(event.data["status"], "disconnected");
}

#[tokio::test]
async fn mcp_adapter_schema_execute_and_provider_snapshot() {
    let url = spawn_fake_mcp().await;
    let manager = Arc::new(remote_manager(&url, std::env::temp_dir().as_path()));
    manager.connect("remote").await.unwrap();
    let snapshot = manager.connected_tools();
    assert_eq!(snapshot.len(), 2);
    let provider = McpToolProvider::new(Arc::clone(&manager));
    let session: escape_types::SessionInfo = serde_json::from_value(json!({
        "id": "ses_test",
        "projectID": "prj_test",
        "cost": 0.0,
        "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
        "time": {"created": 0, "updated": 0},
        "location": {"directory": "."}
    }))
    .unwrap();
    assert_eq!(
        escape_runtime::ToolProvider::tools(&provider, &session, "build").len(),
        2
    );

    let (client, tool) = snapshot
        .iter()
        .find(|(_, tool)| tool.name == "echo")
        .cloned()
        .unwrap();
    let adapter = McpToolAdapter::new(Arc::clone(&client), tool);
    assert_eq!(adapter.name(), "remote_echo");
    assert_eq!(adapter.description(), "Echo the value");
    assert_eq!(
        adapter.schema()["properties"]["expectation"]["type"],
        "object"
    );
    let tool_context = ToolContext {
        session_id: "ses_test".to_owned(),
        directory: PathBuf::from("."),
        cwd: PathBuf::from("."),
        cancel: None,
        whole_read: false,
    };
    let result = adapter
        .execute(
            &tool_context,
            json!({
                "value": "hi",
                "expectation": {"why": "test", "expect_seconds": 5, "intervene_after_seconds": 10}
            }),
        )
        .await
        .unwrap();
    assert_eq!(result.output.as_deref(), Some("echo-ok"));
    assert!(
        result.content.is_none(),
        "text-only results use the default"
    );

    let (client, tool) = snapshot
        .iter()
        .find(|(_, tool)| tool.name == "media")
        .cloned()
        .unwrap();
    let adapter = McpToolAdapter::new(client, tool);
    let result = adapter.execute(&tool_context, json!({})).await.unwrap();
    let content = result.content.expect("media content");
    assert_eq!(content[0], json!({"type": "text", "text": "part"}));
    assert_eq!(
        content[1],
        json!({
            "type": "file",
            "uri": "data:image/png;base64,aW1n",
            "mime": "image/png"
        })
    );
    assert_eq!(result.metadata.unwrap()["structured"]["answer"], 42);
    assert_eq!(result.output.as_deref(), Some("part"));

    manager.disconnect("remote").await;
    assert!(manager.connected_tools().is_empty());
}
