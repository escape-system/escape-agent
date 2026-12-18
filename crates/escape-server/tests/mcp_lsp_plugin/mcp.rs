use std::path::Path;
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_mcp::McpConfig;
use escape_server::data::mcp::McpManager;
use escape_server::router;
use jsonc_parser::ParseOptions;
use serde_json::{Value, json};

use crate::support::{call, state};

fn manager(config_dir: &Path) -> McpManager {
    let config = McpConfig::from_value(&json!({
        "servers": {
            "alpha": {"type": "local", "command": ["definitely-not-spawned-mcp"]},
            "off": {
                "type": "remote",
                "url": "https://mcp.invalid/mcp",
                "disabled": true
            }
        }
    }))
    .unwrap();
    McpManager::new(config, std::env::temp_dir()).with_config_dir(config_dir)
}

fn read_jsonc(path: &Path) -> Value {
    jsonc_parser::parse_to_serde_value(
        &std::fs::read_to_string(path).unwrap(),
        &ParseOptions::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn mcp_without_manager_is_503() {
    let workspace = tempfile::tempdir().unwrap();
    let app = router(state(workspace.path()));
    let (status, _) = call(&app, Method::GET, "/api/mcp", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = call(&app, Method::GET, "/api/mcp/resource", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn mcp_status_never_connects() {
    let workspace = tempfile::tempdir().unwrap();
    let app = router(state(workspace.path()).with_mcp(Arc::new(manager(workspace.path()))));

    let (status, value) = call(&app, Method::GET, "/api/mcp", None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = value.unwrap()["data"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 2);
    let alpha = rows.iter().find(|row| row["name"] == "alpha").unwrap();
    assert_eq!(alpha["type"], "local");
    assert_eq!(alpha["status"], "disconnected");
    assert!(alpha.get("tools").is_none(), "no catalog before connecting");
    let off = rows.iter().find(|row| row["name"] == "off").unwrap();
    assert_eq!(off["type"], "remote");
    assert_eq!(off["status"], "disabled");

    let (status, value) = call(&app, Method::GET, "/api/mcp/resource", None).await;
    assert_eq!(status, StatusCode::OK);
    let data = value.unwrap()["data"].clone();
    assert_eq!(data["resources"].as_array().unwrap().len(), 0);
    assert_eq!(data["templates"].as_array().unwrap().len(), 0);
    assert!(
        data.get("servers").is_none(),
        "catalog is merged, not per server"
    );
}

#[tokio::test]
async fn mcp_put_and_delete_persist_global_config() {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(
        workspace.path().join("escape.jsonc"),
        "{\n // keep me\n \"model\": \"fake/model\",\n}",
    )
    .unwrap();
    let app = router(state(workspace.path()).with_mcp(Arc::new(manager(workspace.path()))));

    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/experimental/mcp/alpha",
        Some(json!({"config": {"type": "local", "command": ["x"]}})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let document = read_jsonc(&workspace.path().join("escape.jsonc"));
    assert_eq!(document["model"], "fake/model", "unrelated keys survive");
    assert_eq!(document["mcp"]["servers"]["alpha"]["command"], json!(["x"]));

    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/experimental/mcp/beta",
        Some(json!({"config": {"type": "remote", "url": "https://example.invalid/mcp"}})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let document = read_jsonc(&workspace.path().join("escape.jsonc"));
    assert_eq!(
        document["mcp"]["servers"]["beta"]["url"],
        "https://example.invalid/mcp"
    );

    let (status, _) = call(&app, Method::DELETE, "/api/experimental/mcp/beta", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let document = read_jsonc(&workspace.path().join("escape.jsonc"));
    assert!(document["mcp"]["servers"].get("beta").is_none());
    assert!(document["mcp"]["servers"].get("alpha").is_some());

    let (status, _) = call(&app, Method::DELETE, "/api/experimental/mcp/beta", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/experimental/mcp/broken",
        Some(json!({"config": {"type": "local"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn mcp_control_errors_are_honest() {
    let workspace = tempfile::tempdir().unwrap();
    let app = router(state(workspace.path()).with_mcp(Arc::new(manager(workspace.path()))));

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/experimental/mcp/unknown/connect",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/experimental/mcp/unknown/disconnect",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/experimental/mcp/off/connect",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
